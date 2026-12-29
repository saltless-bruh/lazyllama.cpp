//! The VRAM/RAM oracle: footprint estimation from profile metadata and the fit check against
//! total capacity (extracted from `control_api` in T2.3). The router evicts the resident model on
//! load (`--models-max 1`), so the check is against TOTAL capacity minus a reserve.
use serde::Serialize;

use crate::proxy::{ControlApi, ProfileMeta};
use crate::telemetry::nvidia_smi::vram_total_gb;
use crate::telemetry::system::total_ram_gb;

#[derive(Serialize)]
pub struct OomInfo {
    pub need_vram_gb: f64,
    pub total_vram_gb: f64,
    pub need_ram_gb: f64,
    pub total_ram_gb: f64,
}

/// The oracle's decision on one profile, with the numbers it used (REQ-PROF-005/AC1).
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct OracleVerdict {
    pub ok: bool,
    pub need_vram_gb: f64,
    pub total_vram_gb: f64,
    pub need_ram_gb: f64,
    pub total_ram_gb: f64,
    pub reserve_vram_gb: f64,
    pub reserve_ram_gb: f64,
}

/// Whether `prof` fits: its estimate plus the reserve within the total, for VRAM and RAM.
pub fn judge(
    prof: &ProfileMeta,
    total_vram_gb: f64,
    total_ram_gb: f64,
    reserve_vram_gb: f64,
    reserve_ram_gb: f64,
) -> OracleVerdict {
    let (need_v, need_r) = estimate_footprint(prof);
    OracleVerdict {
        ok: need_v + reserve_vram_gb <= total_vram_gb && need_r + reserve_ram_gb <= total_ram_gb,
        need_vram_gb: need_v,
        total_vram_gb,
        need_ram_gb: need_r,
        total_ram_gb,
        reserve_vram_gb,
        reserve_ram_gb,
    }
}

impl ControlApi {
    pub(crate) async fn verdict(&self, prof: &ProfileMeta) -> OracleVerdict {
        judge(
            prof,
            vram_total_gb().await,
            total_ram_gb().await,
            self.reserve_vram_gb,
            self.reserve_ram_gb,
        )
    }

    /// Oracle: does `prof` fit once the incumbent is evicted? With --models-max 1
    /// the router evicts the resident model on load, so we check against TOTAL
    /// capacity minus a reserve — not current free.
    pub(crate) async fn oracle(&self, prof: &ProfileMeta) -> Result<(f64, f64), OomInfo> {
        let v = self.verdict(prof).await;
        if v.ok {
            Ok((v.need_vram_gb, v.need_ram_gb))
        } else {
            Err(OomInfo {
                need_vram_gb: v.need_vram_gb,
                total_vram_gb: v.total_vram_gb,
                need_ram_gb: v.need_ram_gb,
                total_ram_gb: v.total_ram_gb,
            })
        }
    }
}

pub(crate) fn basename(s: &str) -> String {
    std::path::Path::new(s)
        .file_name()
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_else(|| s.into())
}
pub(crate) fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

pub(crate) fn estimate_footprint(p: &ProfileMeta) -> (f64, f64) {
    if let (Some(v), Some(r)) = (p.est_vram_gb, p.est_ram_gb) {
        return (v, r);
    }
    let params_b = parse_params_b(&p.model).unwrap_or(8.0);
    let bpw = parse_bpw(&p.model);
    let weights = params_b * bpw / 8.0;
    if p.offload {
        // experts -> RAM; ~15% (attention/shared) stays in VRAM
        (
            round1(weights * 0.15 + p.est_vram_gb.unwrap_or(0.0).max(2.0)),
            round1(weights * 0.85),
        )
    } else {
        (round1(weights + 1.5), 0.0) // +~1.5 GB KV/compute slack for a fully-resident model
    }
}
fn parse_params_b(name: &str) -> Option<f64> {
    let up = name.to_uppercase().replace(['-', '_', '.'], " ");
    for w in up.split_whitespace() {
        if let Some(s) = w.strip_suffix('B')
            && let Ok(n) = s.parse::<f64>()
            && (0.3..2000.0).contains(&n)
        {
            return Some(n);
        }
    }
    None
}
fn parse_bpw(name: &str) -> f64 {
    let up = name.to_uppercase();
    if up.contains("Q2_K") {
        2.6
    } else if up.contains("Q3_K") || up.contains("IQ3") {
        3.5
    } else if up.contains("IQ4_XS") {
        4.3
    } else if up.contains("Q4_K") || up.contains("IQ4") {
        4.85
    } else if up.contains("Q5_K") || up.contains("Q5_") {
        5.5
    } else if up.contains("Q6_K") {
        6.6
    } else if up.contains("Q8_0") {
        8.5
    } else if up.contains("F16") || up.contains("BF16") {
        16.0
    } else {
        5.0
    }
}

#[cfg(test)]
mod tests {
    // tests may unwrap: a panic is the failure signal (REQ-CI-007 scopes the deny to non-test code)
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn meta(model: &str, offload: bool, v: Option<f64>, r: Option<f64>) -> ProfileMeta {
        ProfileMeta {
            model: model.into(),
            offload,
            est_vram_gb: v,
            est_ram_gb: r,
            serve: true,
            server: None,
            files_authoritative: false,
            runtime: None,
            profile: None,
        }
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn parse_params_b_reads_the_first_size_token() {
        for (name, want) in [
            ("Model3-30B-A3B-Q4_K_M.gguf", Some(30.0)),
            ("llama-2-7b-chat.Q8_0.gguf", Some(7.0)),
            ("gemma-3-270M.gguf", None),
            ("mistral.gguf", None),
            ("model-9000B.gguf", None),
        ] {
            assert_eq!(parse_params_b(name), want, "{name}");
        }
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn parse_bpw_maps_quant_names() {
        for (name, want) in [
            ("m-Q2_K.gguf", 2.6),
            ("m-Q3_K_M.gguf", 3.5),
            ("m-IQ3_XXS.gguf", 3.5),
            ("m-IQ4_XS.gguf", 4.3),
            ("m-Q4_K_M.gguf", 4.85),
            ("m-IQ4_NL.gguf", 4.85),
            ("m-Q5_K_M.gguf", 5.5),
            ("m-Q5_0.gguf", 5.5),
            ("m-Q6_K.gguf", 6.6),
            ("m-Q8_0.gguf", 8.5),
            ("m-F16.gguf", 16.0),
            ("m-BF16.gguf", 16.0),
            ("m.gguf", 5.0),
        ] {
            assert_eq!(parse_bpw(name), want, "{name}");
        }
    }

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn estimate_footprint_overrides_and_heuristics() {
        assert_eq!(
            estimate_footprint(&meta("x-30B-Q4_K_M.gguf", true, Some(3.0), Some(4.0))),
            (3.0, 4.0)
        );
        assert_eq!(
            estimate_footprint(&meta("llama-7b-Q8_0.gguf", false, None, None)),
            (8.9, 0.0)
        );
        assert_eq!(
            estimate_footprint(&meta("Model3-30B-A3B-Q4_K_M.gguf", true, None, None)),
            (4.7, 15.5)
        );
        assert_eq!(
            estimate_footprint(&meta("Model3-30B-A3B-Q4_K_M.gguf", true, Some(3.0), None)),
            (5.7, 15.5)
        );
        assert_eq!(
            estimate_footprint(&meta("mystery.gguf", false, None, None)),
            (6.5, 0.0)
        );
    }
}
