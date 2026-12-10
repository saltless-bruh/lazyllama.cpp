//! The loopback admin token (REQ-SEC-007/AC1): fresh random bytes per daemon start, written
//! 0600 next to the socket, so same-user clients can read it and nobody else can.
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// 32 random bytes, hex-encoded.
const TOKEN_BYTES: usize = 32;

#[derive(Clone)]
pub struct AdminToken(String);

impl std::fmt::Debug for AdminToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AdminToken(***)")
    }
}

impl AdminToken {
    /// Generate a token and replace `path` atomically (tmp file 0600, then rename).
    pub fn generate_and_write(path: &Path) -> std::io::Result<AdminToken> {
        let token = AdminToken(random_hex()?);
        write_private(path, &token.0)?;
        Ok(token)
    }

    pub fn secret(&self) -> &str {
        &self.0
    }
}

/// Replace `path` atomically with `secret`, mode 0600 (tmp file, then rename).
pub(crate) fn write_private(path: &Path, secret: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(secret.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// `TOKEN_BYTES` random bytes from the kernel, hex-encoded.
pub(crate) fn random_hex() -> std::io::Result<String> {
    let mut buf = [0u8; TOKEN_BYTES];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Verifies: REQ-SEC-007/AC1
    #[test]
    fn each_start_writes_a_new_private_token() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("admin.token");
        let a = AdminToken::generate_and_write(&p).unwrap();
        let b = AdminToken::generate_and_write(&p).unwrap();
        assert_ne!(a.secret(), b.secret());
        assert_eq!(a.secret().len(), TOKEN_BYTES * 2);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), b.secret());
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!format!("{a:?}").contains(a.secret()));
    }
}
