//! One UAC request per confirmed selection. The service never accepts termination requests.
use rwpi_data::collectors::{elevation, process_control};
use rwpi_data::model::process_map::ProcessId;

const HELPER: &str = "--end-processes";

// The helper can return only an exit code. Keep the Win32 error in the low
// word and use the high word for the operation and index in the frozen list.
const OPERATIONS: &[&str] = &[
    "OpenProcess",
    "GetProcessTimes",
    "IsProcessCritical",
    "TerminateProcess",
];

fn exit_code(ids: &[ProcessId], failure: &process_control::TerminationError) -> i32 {
    let error = failure.error.raw_os_error().unwrap_or(5);
    let index = ids.iter().position(|id| id.pid == failure.pid);
    let operation = OPERATIONS.iter().position(|&op| op == failure.operation);
    match (index, operation) {
        (Some(i), Some(op)) if i < 4096 && (1..=65535).contains(&error) => {
            ((op as i32 + 1) << 28) | ((i as i32) << 16) | error
        }
        _ => error,
    }
}

fn helper_error(ids: &[ProcessId], code: u32) -> anyhow::Error {
    let index = ((code >> 16) & 0xfff) as usize;
    if let Some((id, &operation)) = ids.get(index).zip(
        (code >> 28)
            .checked_sub(1)
            .and_then(|op| OPERATIONS.get(op as usize)),
    ) {
        return process_control::TerminationError {
            pid: id.pid,
            operation,
            error: std::io::Error::from_raw_os_error((code & 0xffff) as i32),
        }
        .into();
    }
    std::io::Error::from_raw_os_error(code as i32).into()
}

fn arguments(ids: &[ProcessId]) -> Vec<String> {
    std::iter::once(HELPER.to_owned())
        .chain(
            ids.iter()
                .map(|id| format!("{}:{}", id.pid, id.create_time)),
        )
        .collect()
}

fn targets(args: &[String]) -> Option<Vec<ProcessId>> {
    if args.is_empty() {
        return None;
    }
    args.iter()
        .map(|arg| {
            let (pid, time) = arg.split_once(':')?;
            Some(ProcessId {
                pid: pid.parse().ok()?,
                create_time: time.parse().ok()?,
            })
        })
        .collect()
}

pub fn run_helper(args: &[String]) {
    if args.first().is_none_or(|flag| flag != HELPER) {
        return;
    }
    let Some(ids) = targets(&args[1..]).filter(|_| elevation::is_elevated()) else {
        std::process::exit(1);
    };
    let code = match process_control::terminate(&ids) {
        Ok(()) => 0,
        Err(e) => exit_code(&ids, &e),
    };
    std::process::exit(code);
}

pub fn end(ids: &[ProcessId], needs_admin: bool) -> anyhow::Result<()> {
    if needs_admin && !elevation::is_elevated() {
        match elevation::run_elevated(&std::env::current_exe()?, arguments(ids))? {
            None | Some(0) => Ok(()),
            Some(code) => Err(helper_error(ids, code)),
        }
    } else {
        Ok(process_control::terminate(ids)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_reports_the_failing_group_member_and_preserves_plain_errors() {
        let ids = [
            ProcessId {
                pid: 100,
                create_time: 1,
            },
            ProcessId {
                pid: 90000,
                create_time: 2,
            },
        ];
        for &operation in OPERATIONS {
            let failure = process_control::TerminationError {
                pid: ids[1].pid,
                operation,
                error: std::io::Error::from_raw_os_error(5),
            };
            let code = exit_code(&ids, &failure);
            assert_eq!(
                helper_error(&ids, code as u32).to_string(),
                failure.to_string()
            );
        }
        assert_eq!(
            helper_error(&ids, 5)
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(5)
        );
    }

    #[test]
    fn elevation_preserves_every_instance_and_rejects_partial_arguments() {
        let ids = [
            ProcessId {
                pid: 100,
                create_time: 123,
            },
            ProcessId {
                pid: 200,
                create_time: u64::MAX,
            },
        ];
        let mut args = arguments(&ids);
        assert_eq!(args[0], HELPER);
        assert_eq!(targets(&args[1..]).as_deref(), Some(ids.as_slice()));
        args.push("300".into());
        assert_eq!(targets(&args[1..]), None);
        assert_eq!(targets(&[]), None);
    }
}
