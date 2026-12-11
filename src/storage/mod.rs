//! Persistence (REQ-ARCH-003/AC2): the only module that reads or writes the console history, router preset INI, and
//! crash-dump files. HTTP, process, and TUI modules call in here instead of touching the disk.
pub mod crash_dump;
pub mod history;
pub mod presets;
pub mod router_ini;
