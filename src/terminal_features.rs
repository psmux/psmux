/// Client terminal capabilities. Bit assignments are part of the attach protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalFeatures(u64);

impl TerminalFeatures {
    pub const COLOR_256: Self = Self(1 << 0);
    pub const RGB: Self = Self(1 << 1);
    pub const HYPERLINKS: Self = Self(1 << 2);
    pub const TITLE: Self = Self(1 << 3);
    /// Reported by a client only when its `-T` names it. Otherwise the server
    /// takes it from `terminal-features` and the client's TERM, see
    /// [`Self::with_option`].
    pub const PROGRESSBAR: Self = Self(1 << 4);

    pub const fn from_bits(bits: u64) -> Self { Self(bits) }
    pub const fn bits(self) -> u64 { self.0 }
    pub const fn contains(self, feature: Self) -> bool { self.0 & feature.0 == feature.0 }
    /// This mask with `feature` set or cleared.
    pub const fn with(self, feature: Self, on: bool) -> Self {
        if on { Self(self.0 | feature.0) } else { Self(self.0 & !feature.0) }
    }

    /// The features a `-T features` client flag names, added to `self` as
    /// tmux adds them (`tty_parse_features(optarg, ":,", &feat, NULL)`,
    /// tmux.c:476 and tty-features.c:426 at tag 3.8): names split at `:` or
    /// `,`, a name in any case, `name@` takes the feature back out, and a
    /// name tmux does not know ends the list. A feature tmux knows and psmux
    /// keeps no bit for is read and changes nothing.
    pub fn with_client_flag(self, value: &str) -> Self {
        let mut features = self;
        for name in value.split([':', ',']) {
            let (name, remove) = match name.strip_suffix('@') {
                Some(name) => (name, true),
                None => (name, false),
            };
            if !TMUX_FEATURES.iter().any(|known| known.eq_ignore_ascii_case(name)) {
                break;
            }
            if let Some((feature, _)) = Self::NAMED.iter().find(|(_, known)| known.eq_ignore_ascii_case(name)) {
                features = features.with(*feature, !remove);
            }
        }
        features
    }

    /// These features, a client's own report, with `terminal-features` read on
    /// top of them for a client with this TERM. tmux adds the client's features
    /// first (`c->term_features |= feat`, server-client.c:2928 at tag 3.8), so
    /// a `name@` in the option still takes one away. The option is read as tmux
    /// reads it (tty-term.c:619-629), and so is each element's list
    /// (`tty_parse_features`, tty-features.c:426): elements in array order, a
    /// name in any case, `name@` removes the feature and stops any later
    /// element adding it, and a name tmux does not know ends that element.
    ///
    /// Only the features in [`Self::FROM_OPTION`] change. The others stay as
    /// reported, because nothing psmux writes depends on them yet.
    pub fn with_option<I, S>(self, entries: I, term: &str) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let (mut features, mut removed) = (self, Self(0));
        for entry in entries {
            let Some((pattern, names)) = crate::terminal_overrides::split_pattern(entry.as_ref()) else {
                continue;
            };
            if !crate::terminal_overrides::fnmatch(&pattern, term) {
                continue;
            }
            for name in names.split(':') {
                let (name, remove) = match name.strip_suffix('@') {
                    Some(name) => (name, true),
                    None => (name, false),
                };
                if !TMUX_FEATURES.iter().any(|known| known.eq_ignore_ascii_case(name)) {
                    break;
                }
                let Some((feature, _)) = Self::NAMED.iter().find(|(feature, known)| {
                    Self::FROM_OPTION.contains(*feature) && known.eq_ignore_ascii_case(name)
                }) else {
                    continue;
                };
                if remove {
                    features = features.with(*feature, false);
                    removed = removed.with(*feature, true);
                } else if !removed.contains(*feature) {
                    features = features.with(*feature, true);
                }
            }
        }
        features
    }

    /// The features `terminal-features` decides: the ones that gate something
    /// the client writes.
    const FROM_OPTION: Self = Self(Self::HYPERLINKS.0 | Self::PROGRESSBAR.0);

    /// The features psmux keeps a bit for, in the order tmux lists them.
    const NAMED: [(Self, &'static str); 5] = [
        (Self::COLOR_256, "256"), (Self::RGB, "RGB"),
        (Self::HYPERLINKS, "hyperlinks"), (Self::TITLE, "title"),
        (Self::PROGRESSBAR, "progressbar"),
    ];

    pub fn from_hex(report: &str) -> Option<Self> {
        let digits = report.strip_prefix("0x")?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u64::from_str_radix(digits, 16).ok().map(Self::from_bits)
    }
}

impl std::fmt::Display for TerminalFeatures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut separator = "";
        for (feature, name) in Self::NAMED {
            if self.contains(feature) {
                write!(f, "{separator}{name}")?;
                separator = ",";
            }
        }
        Ok(())
    }
}

/// What this process last reported to a server as its terminal's features, its
/// own `-T` included. Until it attaches, what a server takes for a client that
/// reports nothing.
static CLIENT_REPORT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(
    TerminalFeatures::COLOR_256.0 | TerminalFeatures::RGB.0
        | TerminalFeatures::HYPERLINKS.0 | TerminalFeatures::TITLE.0,
);

/// Record the features this client reports as it attaches.
pub fn set_client_report(features: TerminalFeatures) {
    CLIENT_REPORT.store(features.0, std::sync::atomic::Ordering::Relaxed);
}

/// The features this client reported, which `terminal-features` is read on top of.
pub fn client_report() -> TerminalFeatures {
    TerminalFeatures(CLIENT_REPORT.load(std::sync::atomic::Ordering::Relaxed))
}

/// What this process's `-T features` flags named, for the client it becomes.
static CLIENT_FLAG_FEATURES: std::sync::OnceLock<TerminalFeatures> = std::sync::OnceLock::new();

/// Record the features of this invocation's `-T` flags. The first call wins:
/// the flags are read once, before anything attaches.
pub fn set_client_flag_features(features: TerminalFeatures) {
    let _ = CLIENT_FLAG_FEATURES.set(features);
}

/// The features this invocation's `-T` flags named, none when it gave no `-T`.
pub fn client_flag_features() -> TerminalFeatures {
    CLIENT_FLAG_FEATURES.get().copied().unwrap_or(TerminalFeatures::from_bits(0))
}

/// The feature names tmux 3.8 knows (`tty_features`, tty-features.c:391).
/// tmux stops reading an element at a name it does not know, so these decide
/// whether a feature later in the same element is reached.
const TMUX_FEATURES: [&str; 23] = [
    "256", "appesc", "bpaste", "ccolour", "clipboard", "hyperlinks", "cstyle", "extkeys",
    "focus", "ignorefkeys", "margins", "mouse", "osc7", "overline", "progressbar", "rectfill",
    "RGB", "sixel", "strikethrough", "sync", "title", "usstyle", "utf8",
];

#[cfg(test)]
mod tests_issue763_mask {
    use super::*;

    #[test]
    fn hex_reports_retain_all_bits_and_round_trip() {
        for (report, bits) in [
            ("0x0", 0), ("0xf", 15), ("0x000000000000000f", 15),
            ("0x000000000000000000000000f", 15), ("0xAB", 171),
            ("0x8000000000000000", 1u64 << 63), ("0xffffffffffffffff", u64::MAX),
        ] {
            let features = TerminalFeatures::from_hex(report).unwrap();
            assert_eq!(features.bits(), bits, "{report}");
            assert_eq!(TerminalFeatures::from_hex(&format!("{:#x}", features.bits())), Some(features));
        }
    }

    #[test]
    fn malformed_reports_are_not_feature_masks() {
        for report in ["", "0x", "f", "15", "0x+f", "0x-f", "0x1_0", "0xg", "0x f", "0xf ", "0xé"] {
            assert_eq!(TerminalFeatures::from_hex(report), None, "{report:?}");
        }
    }

    #[test]
    fn one_past_u64_is_rejected_instead_of_truncated() {
        assert_eq!(TerminalFeatures::from_hex("0xffffffffffffffff").unwrap().bits(), u64::MAX);
        let overflow = u64::MAX as u128 + 1;
        assert!(overflow > u64::MAX as u128);
        assert_eq!(TerminalFeatures::from_hex(&format!("{overflow:#x}")), None);
    }

    #[test]
    fn known_bit_assignments_and_names_are_stable() {
        let all = TerminalFeatures::from_bits(15);
        for (bits, feature, name) in [
            (1, TerminalFeatures::COLOR_256, "256"), (2, TerminalFeatures::RGB, "RGB"),
            (4, TerminalFeatures::HYPERLINKS, "hyperlinks"), (8, TerminalFeatures::TITLE, "title"),
        ] {
            assert_eq!(feature.bits(), bits);
            assert!(all.contains(feature));
            assert_eq!(TerminalFeatures::from_bits(bits).to_string(), name);
        }
        assert_eq!(all.to_string(), "256,RGB,hyperlinks,title");
    }

    #[test]
    fn unknown_bits_are_retained_but_not_named_or_confused_with_known_flags() {
        let features = TerminalFeatures::from_bits((1u64 << 63) | TerminalFeatures::RGB.bits());
        assert!(features.contains(TerminalFeatures::RGB));
        assert!(!features.contains(TerminalFeatures::HYPERLINKS));
        assert_eq!(features.bits(), 0x8000000000000002);
        assert_eq!(features.to_string(), "RGB");
        assert_eq!(TerminalFeatures::from_bits(1u64 << 63).to_string(), "");
        assert_eq!(TerminalFeatures::from_bits(0).to_string(), "");
    }
}
