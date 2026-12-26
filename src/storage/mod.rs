//! Persistence (REQ-ARCH-003/AC2): the only module that reads or writes the console history, router preset INI, config backups and
//! crash-dump files. HTTP, process, and TUI modules call in here instead of touching the disk.
pub mod config_files;
pub mod crash_dump;
pub mod history;
pub mod presets;
pub mod records;
pub mod router_ini;
