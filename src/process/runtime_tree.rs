//! The external runtime unit's process tree.

/// The external unit's main PID and its descendants (`systemctl show -p MainPID --value`).
pub fn runtime_tree(service_name: &str) -> Vec<u32> {
    let out = std::process::Command::new("systemctl")
        .args(["show", "-p", "MainPID", "--value", service_name])
        .output();
    let Some(root) = out
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        })
        .filter(|p| *p > 0)
    else {
        return vec![];
    };
    tree_of(root)
}

/// Every process that descends from this one: in the daemon, the trees of the managed runtime
/// and of the helpers.
pub fn own_descendants() -> Vec<u32> {
    let mut tree = tree_of(std::process::id());
    tree.retain(|p| *p != std::process::id());
    tree
}

/// `root` first, then every process that descends from it.
pub fn tree_of(root: u32) -> Vec<u32> {
    let mut tree = vec![root];
    let mut i = 0;
    while i < tree.len() {
        let parent = tree[i];
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for e in rd.flatten() {
                let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                let ppid = std::fs::read_to_string(format!("/proc/{pid}/status"))
                    .ok()
                    .and_then(|s| {
                        s.lines()
                            .find_map(|l| l.strip_prefix("PPid:"))
                            .and_then(|v| v.trim().parse::<u32>().ok())
                    });
                if ppid == Some(parent) && !tree.contains(&pid) {
                    tree.push(pid);
                }
            }
        }
        i += 1;
    }
    tree
}
