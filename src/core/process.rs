/// Send SIGTERM to an exact process id using a direct signal call (no `kill` subprocess).
/// Returns true when the signal was delivered.
pub fn send_sigterm(pid: u32) -> bool {
    let Some(pid) = rustix::process::Pid::from_raw(pid as i32) else {
        return false;
    };
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).is_ok()
}
