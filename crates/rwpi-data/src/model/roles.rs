//! What a process does within its application, from its command line.
//!
//! Multi-process programs say so when they start a helper:
//! - Chromium and everything built on it (Chrome, Edge, Electron apps such as
//!   VS Code, Slack, Teams; WebView2) pass `--type=renderer`, `--type=gpu-process`,
//!   `--type=utility --utility-sub-type=network.mojom.NetworkService`, …
//! - Firefox starts helpers with `-contentproc` and ends the command line with the
//!   process type: `tab`, `gpu`, `rdd`, `socket`, `utility`, …
//!
//! Neither names the page or site a content process shows: the browsers keep that
//! mapping to themselves.

use crate::model::apps::{Grouping, ProcessInfo};

/// Role of the process that starts the helpers of a multi-process program.
pub const MAIN_ROLE: &str = "Main process";

/// The role of every process, in `processes` order. A process without a role of
/// its own that shares its image with a helper in its group is the program's main
/// process.
pub fn process_roles(processes: &[ProcessInfo], grouping: &Grouping) -> Vec<Option<String>> {
    let mut roles: Vec<Option<String>> = processes
        .iter()
        .map(|p| p.command_line.as_deref().and_then(role))
        .collect();
    for group in &grouping.groups {
        for &i in &group.processes {
            let has_helper = |image: &str| {
                group
                    .processes
                    .iter()
                    .any(|&j| roles[j].is_some() && processes[j].name.eq_ignore_ascii_case(image))
            };
            // Unknown command lines (unreadable processes) give no evidence.
            if roles[i].is_none()
                && processes[i].command_line.is_some()
                && has_helper(&processes[i].name)
            {
                roles[i] = Some(MAIN_ROLE.into());
            }
        }
    }
    roles
}

/// The role a command line states, if any.
pub fn role(command_line: &str) -> Option<String> {
    let args = split_args(command_line);
    if let Some(kind) = switch(&args, "type") {
        return Some(chromium_role(kind, &args));
    }
    if args.iter().any(|a| a == "-contentproc") {
        return Some(firefox_role(args.last().map_or("", String::as_str)));
    }
    None
}

fn chromium_role(kind: &str, args: &[String]) -> String {
    match kind {
        "renderer" if has_switch(args, "extension-process") => "Extension".into(),
        // VS Code gives each window's renderer its window configuration.
        "renderer" if switch(args, "vscode-window-config").is_some() => "Window".into(),
        "renderer" => "Renderer".into(),
        "gpu-process" => "GPU".into(),
        "crashpad-handler" => "Crash reporter".into(),
        "utility" => {
            switch(args, "utility-sub-type").map_or_else(|| "Utility".into(), utility_role)
        }
        "broker" => "Broker".into(),
        "ppapi" => "Plugin".into(),
        other => capitalize(&other.replace(['-', '_'], " ")),
    }
}

/// Names a Chromium utility process by the service it runs, e.g.
/// `network.mojom.NetworkService`.
fn utility_role(service: &str) -> String {
    let known = match service {
        "network.mojom.NetworkService" => Some("Network"),
        "storage.mojom.StorageService" => Some("Storage"),
        "audio.mojom.AudioService" => Some("Audio"),
        "video_capture.mojom.VideoCaptureService" => Some("Video capture"),
        "data_decoder.mojom.DataDecoderService" => Some("Data decoder"),
        "node.mojom.NodeService" => Some("Node.js"),
        "proxy_resolver.mojom.ProxyResolverFactory" => Some("Proxy resolver"),
        "chrome.mojom.UtilWin" => Some("Windows utility"),
        "on_device_model.mojom.OnDeviceModelService" => Some("On-device AI"),
        "media.mojom.MediaFoundationServiceBroker" => Some("Media"),
        "screen_ai.mojom.ScreenAIServiceFactory" => Some("Screen AI"),
        _ => None,
    };
    if let Some(name) = known {
        return name.into();
    }
    // `printing.mojom.PrintBackendService` → `Printing`.
    match service.split_once(".mojom.") {
        Some((module, _)) if !module.is_empty() => capitalize(&module.replace('_', " ")),
        _ => "Utility".into(),
    }
}

fn firefox_role(kind: &str) -> String {
    match kind {
        "tab" => "Web content".into(),
        "gpu" => "GPU".into(),
        "rdd" => "Media decoder".into(),
        "socket" => "Network".into(),
        "utility" => "Utility".into(),
        "gmplugin" => "Media plugin".into(),
        "vr" => "VR".into(),
        "forkserver" => "Fork server".into(),
        other if !other.is_empty() && other.chars().all(|c| c.is_ascii_alphabetic()) => {
            capitalize(other)
        }
        _ => "Helper".into(),
    }
}

/// The value of `--name=value`.
fn switch<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .find_map(|a| a.strip_prefix("--")?.strip_prefix(name)?.strip_prefix('='))
}

fn has_switch(args: &[String], name: &str) -> bool {
    args.iter()
        .any(|a| a.strip_prefix("--").is_some_and(|rest| rest == name))
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Splits a command line into arguments the way `CommandLineToArgvW` does for the
/// cases that occur here: whitespace separates, double quotes group (and are
/// dropped), `\"` is a literal quote.
pub(crate) fn split_args(command_line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut quoted = false;
    let mut chars = command_line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
                in_arg = true;
            }
            '"' => {
                quoted = !quoted;
                in_arg = true;
            }
            c if c.is_whitespace() && !quoted => {
                if in_arg {
                    args.push(std::mem::take(&mut current));
                    in_arg = false;
                }
            }
            c => {
                current.push(c);
                in_arg = true;
            }
        }
    }
    if in_arg {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::apps::group_processes;

    const CHROME: &str = r#""C:\Program Files\Google\Chrome\Application\chrome.exe""#;
    const FIREFOX: &str = r#""C:\Program Files\Mozilla Firefox\firefox.exe""#;

    #[test]
    fn splits_quoted_arguments() {
        assert_eq!(
            split_args(r#""C:\a b\c.exe" --x="y z" -k  "q\"r" "#),
            [r"C:\a b\c.exe", "--x=y z", "-k", r#"q"r"#]
        );
        assert_eq!(split_args(r#"a """#), ["a", ""]);
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn chromium_roles() {
        let r = |args: &str| role(&format!("{CHROME} {args}"));
        assert_eq!(
            r("--type=renderer --lang=en-US").as_deref(),
            Some("Renderer")
        );
        assert_eq!(
            r("--type=renderer --extension-process").as_deref(),
            Some("Extension")
        );
        assert_eq!(r("--type=gpu-process").as_deref(), Some("GPU"));
        assert_eq!(
            r("--type=crashpad-handler --user-data-dir=x").as_deref(),
            Some("Crash reporter")
        );
        assert_eq!(
            r(r#"--type=utility --utility-sub-type=network.mojom.NetworkService --user-agent="Mozilla/5.0 (Windows NT 10.0)""#)
                .as_deref(),
            Some("Network")
        );
        assert_eq!(
            r("--type=utility --utility-sub-type=printing.mojom.PrintBackendService").as_deref(),
            Some("Printing")
        );
        assert_eq!(r("--type=utility").as_deref(), Some("Utility"));
        assert_eq!(r("--type=some-new_kind").as_deref(), Some("Some new kind"));
        assert_eq!(r("--no-startup-window"), None);
        assert_eq!(role(CHROME), None);
    }

    #[test]
    fn vscode_window_renderer() {
        let cmd =
            r#""C:\Code\Code.exe" --type=renderer --vscode-window-config=vscode:2b23 /prefetch:1"#;
        assert_eq!(role(cmd).as_deref(), Some("Window"));
    }

    #[test]
    fn firefox_roles() {
        let r = |tail: &str| {
            role(&format!(
                r#"{FIREFOX} -contentproc -isForBrowser -prefsHandle 2580:41671 -appDir "C:\Program Files\Mozilla Firefox\browser" {tail}"#
            ))
        };
        assert_eq!(r("- 2 tab").as_deref(), Some("Web content"));
        assert_eq!(r("- 1 gpu").as_deref(), Some("GPU"));
        assert_eq!(r("- 3 rdd").as_deref(), Some("Media decoder"));
        assert_eq!(r("- 7 utility").as_deref(), Some("Utility"));
        assert_eq!(r("- 9 newkind").as_deref(), Some("Newkind"));
        assert_eq!(r("- 9").as_deref(), Some("Helper"));
        assert_eq!(role(&format!("{FIREFOX} -os-autostart")), None);
    }

    fn process(pid: u32, parent_pid: u32, name: &str, command_line: Option<&str>) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent_pid,
            name: name.into(),
            create_time: u64::from(pid),
            command_line: command_line.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn untyped_process_next_to_its_helpers_is_main() {
        let procs = [
            process(1, 0, "firefox.exe", Some(FIREFOX)),
            process(
                2,
                1,
                "firefox.exe",
                Some(&format!("{FIREFOX} -contentproc - 2 tab")),
            ),
            // A child of another image with no role stays without one.
            process(3, 1, "crashhelper.exe", Some("crashhelper.exe 1")),
            // Unknown command line: no evidence either way.
            process(4, 1, "firefox.exe", None),
            // Same image in another group, without helpers there.
            process(5, 0, "notepad.exe", Some("notepad.exe")),
        ];
        let grouping = group_processes(&procs);
        let roles = process_roles(&procs, &grouping);
        assert_eq!(
            roles,
            [
                Some(MAIN_ROLE.to_string()),
                Some("Web content".into()),
                None,
                None,
                None,
            ]
        );
    }
}
