//! One UAC request per confirmed selection. The service never accepts termination requests.
use rwpi_data::collectors::{elevation, process_control};
use rwpi_data::model::process_map::ProcessId;

const HELPER: &str = "--end-processes";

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
        Err(e) => e.raw_os_error().unwrap_or(5),
    };
    std::process::exit(code);
}

pub fn end(ids: &[ProcessId], needs_admin: bool) -> anyhow::Result<()> {
    if needs_admin && !elevation::is_elevated() {
        match elevation::run_elevated(&std::env::current_exe()?, arguments(ids))? {
            None | Some(0) => Ok(()),
            Some(code) => Err(std::io::Error::from_raw_os_error(code as i32).into()),
        }
    } else {
        Ok(process_control::terminate(ids)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
