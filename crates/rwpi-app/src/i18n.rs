//! All catalogs are immutable and embedded. Changing languages only switches
//! the index used by subsequent lookups, including those on worker threads.
use std::sync::atomic::{AtomicUsize, Ordering};

use rwpi_data::model::{
    apps::AppKind,
    cpu::{CacheGroup, CacheKind},
    gpu::{engine_names_with, EngineKind, GpuInfo},
    kernel::{Owner, UsePages},
    network::{AdapterKind, TcpState},
    power::BatteryUse,
};

include!(concat!(env!("OUT_DIR"), "/messages.rs"));

static CURRENT: AtomicUsize = AtomicUsize::new(0);

fn current() -> usize {
    CURRENT.load(Ordering::Relaxed)
}

pub fn rtl() -> bool {
    matches!(LANGUAGES[current()].0, "ar-SA" | "fa-IR" | "he-IL")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Language(Option<usize>);

impl Language {
    pub fn parse(tag: &str) -> Self {
        Self(
            LANGUAGES
                .iter()
                .position(|(code, _)| code.eq_ignore_ascii_case(tag)),
        )
    }

    pub fn key(self) -> &'static str {
        self.0.map_or("system", |i| LANGUAGES[i].0)
    }

    pub fn choices() -> impl Iterator<Item = Self> {
        std::iter::once(Self::default()).chain((0..LANGUAGES.len()).map(|i| Self(Some(i))))
    }

    pub fn name(self) -> &'static str {
        self.0.map_or_else(follow_windows, |i| LANGUAGES[i].1)
    }

    pub fn english_name(self) -> &'static str {
        self.0.map_or("Follow Windows", |i| ENGLISH_NAMES[i])
    }

    /// Resolve the selection and report whether displayed text needs refreshing.
    pub fn apply(self) -> bool {
        let index = self.0.unwrap_or_else(|| {
            let preferences =
                rwpi_data::collectors::language::preferred().unwrap_or_else(|error| {
                    tracing::warn!("cannot read preferred UI languages: {error}");
                    Vec::new()
                });
            preferred(preferences.iter().map(String::as_str), LANGUAGES)
        });
        CURRENT.swap(index, Ordering::Relaxed) != index
    }
}

// Windows can supply just a region for Chinese or an explicit script
// alongside a region (e.g. pt-Latn-PT). Prefer the region within a script.
fn preferred<'a>(tags: impl IntoIterator<Item = &'a str>, languages: &[(&str, &str)]) -> usize {
    fn parts(tag: &str) -> (&str, Option<&str>, Option<&str>) {
        let mut parts = tag.split('-');
        let base = parts.next().unwrap_or_default();
        let base = if base.eq_ignore_ascii_case("no") {
            "nb"
        } else {
            base
        };
        let subtag = parts.next();
        let mut script = subtag.filter(|s| s.len() == 4);
        let region = if script.is_some() {
            parts.next()
        } else {
            subtag
        };
        if base.eq_ignore_ascii_case("zh") && script.is_none() {
            script = Some(
                if region.is_some_and(|r| {
                    ["TW", "HK", "MO"]
                        .iter()
                        .any(|code| r.eq_ignore_ascii_case(code))
                }) {
                    "Hant"
                } else {
                    "Hans"
                },
            );
        }
        (base, script, region)
    }
    for tag in tags {
        let (base, script, region) = parts(tag);
        let mut fallback = None;
        for (i, (code, _)) in languages.iter().enumerate() {
            let (language, writing, country) = parts(code);
            if !base.eq_ignore_ascii_case(language)
                || script
                    .zip(writing)
                    .is_some_and(|(a, b)| !a.eq_ignore_ascii_case(b))
            {
                continue;
            }
            if region
                .zip(country)
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            {
                return i;
            }
            fallback.get_or_insert(i);
        }
        if let Some(i) = fallback {
            return i;
        }
    }
    0
}

pub fn application_kind(kind: AppKind) -> &'static str {
    match kind {
        AppKind::Application => app_kind(),
        AppKind::Service => service_kind(),
        AppKind::Windows => component_kind(),
        AppKind::Kernel => kernel_kind(),
    }
}

pub fn battery_state(b: &BatteryUse) -> &'static str {
    if b.charging {
        charging()
    } else if b.discharging {
        discharging()
    } else if b.power_online {
        not_charging()
    } else {
        idle()
    }
}

pub fn adapter_kind(kind: AdapterKind) -> &'static str {
    match kind {
        AdapterKind::Mobile => mobile_broadband(),
        AdapterKind::Tunnel => tunnel(),
        AdapterKind::Other => other(),
        _ => kind.label(),
    }
}

pub fn tcp_state(state: TcpState) -> &'static str {
    match state {
        TcpState::Closed => closed(),
        TcpState::Listen => listening(),
        TcpState::SynSent => connecting(),
        TcpState::SynReceived => accepting(),
        TcpState::Established => established_state(),
        TcpState::FinWait1 | TcpState::FinWait2 | TcpState::Closing | TcpState::LastAck => {
            closing()
        }
        TcpState::CloseWait => peer_closed(),
        TcpState::TimeWait => time_wait(),
        TcpState::DeleteTcb => deleted(),
    }
}

pub fn engine_kind(kind: EngineKind) -> &'static str {
    match kind {
        EngineKind::ThreeD => "3D",
        EngineKind::VideoDecode => video_decode(),
        EngineKind::VideoEncode => video_encode(),
        EngineKind::VideoProcessing => video_processing(),
        EngineKind::SceneAssembly => scene_assembly(),
        EngineKind::Copy => copy(),
        EngineKind::Overlay => overlay(),
        EngineKind::Crypto => crypto(),
        EngineKind::Other => other(),
    }
}

pub fn engine_names(gpu: &GpuInfo) -> Vec<String> {
    engine_names_with(&gpu.engines, |i, e| match e.kind {
        EngineKind::Other if e.driver_name.is_empty() => engine_i(i),
        EngineKind::Other => e.driver_name.clone(),
        kind => engine_kind(kind).into(),
    })
}

pub fn cache_name(group: &CacheGroup) -> String {
    match group.kind {
        CacheKind::Instruction => instruction_cache(group.level),
        CacheKind::Data => data_cache(group.level),
        CacheKind::Trace => trace_cache(group.level),
        CacheKind::Unified => group.name(),
    }
}

pub fn owner_label(owner: &Owner<'_>) -> String {
    match owner {
        Owner::NotFound => not_found().into(),
        Owner::Unknown => not_searched().into(),
        Owner::Company { company, drivers } => {
            format!("{company} ({})", driver_count(drivers.len()))
        }
        Owner::Several(drivers) if drivers.len() > 3 => driver_count(drivers.len()),
        Owner::Several(drivers) if drivers.len() >= 2 => {
            let (last, rest) = drivers.split_last().expect("at least two drivers");
            let names = rest.iter().map(|d| d.name.as_str()).collect::<Vec<_>>();
            either_owner(names.join(", "), &last.name)
        }
        _ => owner.label(),
    }
}

pub fn page_use(pages: &UsePages) -> &'static str {
    // The indices are the Windows page use codes in model::kernel::PAGE_USES.
    match pages.page_use {
        0 => process_pages(),
        1 => mapped_file(),
        2 => shareable(),
        3 => page_table(),
        4 => paged_pool(),
        5 => non_paged_pool(),
        6 => system_pte(),
        7 => session_pages(),
        8 => metafile(),
        9 => "AWE",
        10 => driver_locked(),
        11 => kernel_stack(),
        _ => other(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_preference_order_regions_and_scripts() {
        let languages = &[
            ("en-US", ""),
            ("fr-FR", ""),
            ("sr-Latn-RS", ""),
            ("sr-Cyrl-RS", ""),
            ("bs-Latn-BA", ""),
        ];
        assert_eq!(preferred(["ja", "FR-ca", "en-US"], languages), 1);
        assert_eq!(preferred(["sr-Cyrl-BA"], languages), 3);
        assert_eq!(preferred(["sr-Latn"], languages), 2);
        assert_eq!(preferred(["sr"], languages), 2);
        assert_eq!(preferred(["bs-Cyrl", "fr"], languages), 1);
        assert_eq!(preferred(["bs-BA"], languages), 4);
        assert_eq!(preferred(["zh-Hans"], languages), 0);
        assert_eq!(preferred([], languages), 0);
    }

    #[test]
    fn matches_windows_preferences() {
        for (tag, expected) in [
            ("ru", "ru-RU"),
            ("ru-RU", "ru-RU"),
            ("es-ES", "es-ES"),
            ("es-MX", "es-ES"),
            ("es-419", "es-ES"),
            ("zh-CN", "zh-Hans-CN"),
            ("zh-SG", "zh-Hans-CN"),
            ("zh-TW", "zh-Hant-TW"),
            ("ZH-hk", "zh-Hant-TW"),
            ("zh-MO", "zh-Hant-TW"),
            ("zh-Hant", "zh-Hant-TW"),
            ("zh-Hans-HK", "zh-Hans-CN"),
            ("pt", "pt-BR"),
            ("pt-Latn-PT", "pt-PT"),
            ("no-NO", "nb-NO"),
            ("ar-EG", "ar-SA"),
        ] {
            let selected = preferred([tag, "en-US"], LANGUAGES);
            assert_eq!(LANGUAGES[selected].0, expected, "{tag}");
        }
    }

    #[test]
    fn language_choices_round_trip() {
        assert_eq!(LANGUAGES[0].0, "en-US");
        for choice in Language::choices() {
            assert!(!choice.name().is_empty());
            assert!(!choice.english_name().is_empty());
            assert_eq!(Language::parse(choice.key()), choice);
            if let Some(index) = choice.0 {
                assert_eq!(preferred([choice.key()], LANGUAGES), index);
            }
        }
        assert_eq!(Language::parse("unsupported"), Language::default());
    }

    #[test]
    fn renders_labels_and_formatted_messages_in_each_language() -> std::io::Result<()> {
        // Switch repeatedly in one process, isolated from parallel tests
        // that rely on the English default.
        const CHILD: &str = "RWPI_TEST_LANGUAGE_SWITCH";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "i18n::tests::renders_labels_and_formatted_messages_in_each_language",
                ])
                .env(CHILD, "1")
                .output()?;
            assert!(result.status.success(), "{result:?}");
            return Ok(());
        }
        for &(tag, _) in LANGUAGES.iter().skip(1).chain(&LANGUAGES[..1]) {
            let choice = Language::parse(tag);
            assert_eq!(choice.key(), tag);
            assert!(choice.apply());
            assert!(!choice.apply());
            let catalog = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("locales")
                    .join(format!("{tag}.txt")),
            )?;
            let label = catalog
                .lines()
                .find_map(|line| line.strip_prefix("settings = "));
            assert_eq!(Some(settings()), label, "{tag}");
            assert_eq!(rtl(), matches!(tag, "ar-SA" | "he-IL" | "fa-IR"));
            assert!(seconds_ago(42).contains("42"));
            assert!(settings_saved().contains(r"%APPDATA%\RWPI\settings.txt"));
            assert_eq!(ram_chart_tip("A", "B", 23.5, "C").lines().count(), 3);
        }
        Ok(())
    }
}
