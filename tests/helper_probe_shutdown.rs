#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A daemon that stops while it probes a helper's runtime takes the probe's processes with it,
//! with the real daemon and a helper runtime whose `--help` does not return.
mod common;

use common::daemon_proc::{DaemonProc, ShortDir, free_port, wait_exit};
use common::runtime_rig::proc_stat;
use rustix::process::{Pid, Signal, kill_process};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

fn running(pid: u32) -> bool {
    proc_stat(pid).is_some_and(|p| !p.zombie)
}

fn signal(pid: u32, signal: Signal) {
    // ignored: the process may have ended already, which is what the test wants
    let _ = kill_process(Pid::from_raw(pid as i32).unwrap(), signal);
}

/// Verifies: REQ-RT-023/AC5
#[test]
fn a_stop_during_a_helper_probe_leaves_none_of_its_processes() {
    let root = ShortDir::new("pr");
    let dir = &root.0;
    let pids = dir.join("pids");
    // a wrapper that hangs: the probe starts the shell, and the shell starts another process
    let script = dir.join("llama-server");
    let body = format!(
        "#!/bin/sh\nsleep 600 &\necho \"$$ $!\" > {0}.tmp && mv {0}.tmp {0}\nwait\n",
        pids.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let model = dir.join("m.gguf");
    std::fs::write(&model, [b"GGUF".as_slice(), &[0; 28]].concat()).unwrap();
    let control = free_port();
    let config = format!(
        "schema_version = 2\n[daemon]\nport = {control}\ndefault_runtime = \"r\"\n\
         service_name = \"lazyllama-test-none\"\n[security]\nrequire_auth = false\n\
         [upstream]\nport = {}\n\
         [runtimes.r]\ntype = \"llama.cpp\"\nserver = {:?}\n\
         [runtimes.h]\ntype = \"llama.cpp\"\nserver = {:?}\n\
         [profiles.A]\nruntime = \"r\"\nmodel = {gg}\n\
         [helpers.embed]\nrole = \"embedding\"\nruntime = \"h\"\nmodel = {gg}\nport = {}\n",
        free_port(),
        // the main runtime fails its probe at once: the stop must not wait for it
        "/bin/false",
        script,
        free_port(),
        gg = format!("{:?}", model.display().to_string()),
    );
    let state = dir.join("state").display().to_string();
    let mut d = DaemonProc::start_config(control, &config, &[("XDG_STATE_HOME", &state)]);
    let end = Instant::now() + WAIT;
    let text = loop {
        if let Ok(t) = std::fs::read_to_string(&pids) {
            break t;
        }
        assert!(Instant::now() < end, "no probe started:\n{}", d.log());
        std::thread::sleep(Duration::from_millis(5));
    };
    let probe: Vec<u32> = text
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();

    signal(d.child.id(), Signal::TERM);
    assert!(wait_exit(&mut d.child, WAIT).is_some(), "{}", d.log());
    // a stop that waited for the probe's own time limit leaves this line, and proves nothing
    // about the processes below: the time limit ended them
    let log = d.log();
    assert!(!log.contains("did not answer within"), "{log}");
    // SIGKILL is delivered, not awaited: give the kernel a moment to end them
    let end = Instant::now() + Duration::from_secs(5);
    while probe.iter().any(|p| running(*p)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    let left: Vec<u32> = probe.iter().copied().filter(|p| running(*p)).collect();
    for pid in &left {
        signal(*pid, Signal::KILL);
    }
    assert!(
        left.is_empty(),
        "left running: {left:?} of {probe:?}\n{}",
        d.log()
    );
}
