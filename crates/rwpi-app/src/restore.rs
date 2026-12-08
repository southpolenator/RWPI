//! Window placement and screen handed from an instance to its elevated restart on
//! the command line, so the restarted window opens where the old one was.

const PLACEMENT_ARG: &str = "--restore-window=";
const SCREEN_ARG: &str = "--restore-screen=";

/// Window bounds in logical pixels; for a maximized window, the bounds it returns
/// to when restored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub maximized: bool,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// What a restarted instance should restore.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Restore {
    pub placement: Option<Placement>,
    /// Screen identifier, see `app::Screen::id`.
    pub screen: Option<String>,
}

impl Restore {
    /// Reads the restore arguments; other arguments are ignored.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Self {
        let mut restore = Self::default();
        for arg in args {
            if let Some(value) = arg.strip_prefix(PLACEMENT_ARG) {
                restore.placement = parse_placement(value);
            } else if let Some(value) = arg.strip_prefix(SCREEN_ARG) {
                restore.screen = Some(value.to_string());
            }
        }
        restore
    }

    /// `args` without earlier restore arguments, followed by this state's.
    pub fn args(&self, args: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut out: Vec<String> = args
            .into_iter()
            .filter(|a| !a.starts_with(PLACEMENT_ARG) && !a.starts_with(SCREEN_ARG))
            .collect();
        if let Some(p) = self.placement {
            let state = if p.maximized { "maximized" } else { "windowed" };
            out.push(format!(
                "{PLACEMENT_ARG}{state},{},{},{},{}",
                p.x, p.y, p.width, p.height
            ));
        }
        if let Some(screen) = &self.screen {
            out.push(format!("{SCREEN_ARG}{screen}"));
        }
        out
    }
}

fn parse_placement(value: &str) -> Option<Placement> {
    let (state, rest) = value.split_once(',')?;
    let maximized = match state {
        "maximized" => true,
        "windowed" => false,
        _ => return None,
    };
    let numbers: Vec<f32> = rest
        .split(',')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [x, y, width, height] = numbers[..] else {
        return None;
    };
    // A window must stay usable even if the argument was edited by hand.
    (width >= 100. && height >= 100.).then_some(Placement {
        maximized,
        x,
        y,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_replaces_earlier_restore_args() {
        let restore = Restore {
            placement: Some(Placement {
                maximized: true,
                x: -10.5,
                y: 20.,
                width: 1280.,
                height: 860.,
            }),
            screen: Some("memory-applications".into()),
        };
        let old = ["--verbose".to_string(), format!("{SCREEN_ARG}overview")];
        let args = restore.args(old);
        assert_eq!(args[0], "--verbose");
        assert_eq!(args.len(), 3);
        assert_eq!(Restore::parse(args), restore);
    }

    #[test]
    fn ignores_malformed_placement() {
        for value in [
            "",
            "windowed",
            "windowed,1,2,3",
            "tiny,0,0,800,600",
            "windowed,0,0,5,5",
        ] {
            let restore = Restore::parse([format!("{PLACEMENT_ARG}{value}")]);
            assert_eq!(restore.placement, None, "{value}");
        }
    }
}
