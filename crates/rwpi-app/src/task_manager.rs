//! Elevation for Settings and startup through the Task Manager replacement.
use rwpi_data::collectors::{
    elevation,
    task_manager::{self, Action, LAUNCH_ARG},
};

const HELPER: &str = "--configure-task-manager";

fn arguments(action: Action, pid: u32) -> Vec<String> {
    let verb = match action {
        Action::Replace => "replace",
        Action::Restore => "restore",
        Action::Update => "update",
    };
    vec![HELPER.into(), verb.into(), pid.to_string()]
}

/// Wait for the helper off the UI thread. False means the user declined UAC.
pub fn change(action: Action) -> anyhow::Result<bool> {
    let args = arguments(action, std::process::id());
    match elevation::run_elevated(&std::env::current_exe()?, args)? {
        None => Ok(false),
        Some(0) => Ok(true),
        Some(code) => Err(std::io::Error::from_raw_os_error(code as i32).into()),
    }
}

fn helper(args: &[String]) -> Option<(Action, u32)> {
    let [flag, verb, pid] = args else { return None };
    if flag != HELPER {
        return None;
    }
    let action = match verb.as_str() {
        "replace" => Action::Replace,
        "restore" => Action::Restore,
        "update" => Action::Update,
        _ => return None,
    };
    Some((action, pid.parse().ok()?))
}

pub fn run_helper(args: &[String]) {
    if let Some((action, pid)) = helper(args) {
        let code = match task_manager::apply(action) {
            Ok(()) => 0,
            Err(e) => e.raw_os_error().unwrap_or(1),
        };
        elevation::hand_foreground_to(pid);
        std::process::exit(code);
    }
}

/// Windows appends Task Manager's arguments. Never interpret them as RWPI
/// options or forward them to an elevated restart.
pub fn app_args() -> Vec<String> {
    filter_args(std::env::args_os().skip(1))
}

fn filter_args(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    let mut args = args.peekable();
    if args.peek().is_some_and(|arg| arg == LAUNCH_ARG) {
        return Vec::new();
    }
    args.filter_map(|arg| arg.into_string().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_the_original_task_manager_command_line() {
        let args = [
            LAUNCH_ARG,
            "taskmgr.exe",
            "--new-window",
            "--restore-screen=cpu",
            "--output-pipe=untrusted",
        ];
        assert!(filter_args(args.into_iter().map(Into::into)).is_empty());
        let restart = ["--restore-screen=cpu"];
        assert_eq!(filter_args(restart.into_iter().map(Into::into)), restart);
    }

    #[test]
    fn helper_only_accepts_its_own_invocation() {
        for action in [Action::Replace, Action::Restore, Action::Update] {
            let mut args = arguments(action, 731);
            assert_eq!(helper(&args), Some((action, 731)));
            args.insert(0, LAUNCH_ARG.into());
            assert_eq!(helper(&args), None);
        }
    }
}
