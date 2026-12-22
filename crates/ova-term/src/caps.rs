//! Terminal capability detection.
//!
//! Two sources, combined. First, **environment heuristics** ([`TermEnv`] →
//! [`Capabilities::from_env`]): cheap, synchronous, and enough to pick a safe
//! baseline. Second, a bounded **query/response probe**: Ova writes a couple of
//! standard requests (DECRQM for DEC 2026, then DA1 as a sentinel) and parses
//! the replies with [`parse_probe`] to refine sixel support and Synchronized
//! Output. The probe *I/O* lives in [`crate::terminal`]; the parsing here is
//! pure and tested.
//!
//! As of M1 the probe also sends, behind the alternate screen, the kitty
//! graphics query and the two XTWINOPS size reports (to derive the per-cell
//! pixel size the sixel/kitty/iTerm2 encoders rasterize against). See
//! docs/DECISIONS.md (ADR-0005).

/// How richly this terminal can display images, from least to most capable.
///
/// Ordered so `tier.max(other)` means "at least this good".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImageTier {
    /// No inline images at all (e.g. a pipe, or a non-truecolor/dumb terminal).
    None,
    /// Universal fallback: two vertical pixels per cell via the `▀` glyph.
    HalfBlock,
    /// DEC sixel graphics.
    Sixel,
    /// iTerm2 inline images (OSC 1337).
    Iterm2,
    /// The kitty graphics protocol.
    Kitty,
}

impl ImageTier {
    /// A short human label for the status line.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ImageTier::None => "none",
            ImageTier::HalfBlock => "half-block",
            ImageTier::Sixel => "sixel",
            ImageTier::Iterm2 => "iTerm2",
            ImageTier::Kitty => "kitty",
        }
    }

    /// Whether any kind of image can be shown.
    #[must_use]
    pub const fn can_image(self) -> bool {
        !matches!(self, ImageTier::None)
    }

    /// Whether inline video is practical — i.e. a real graphics protocol, not
    /// the (degraded) half-block fallback.
    #[must_use]
    pub const fn can_video(self) -> bool {
        matches!(
            self,
            ImageTier::Sixel | ImageTier::Iterm2 | ImageTier::Kitty
        )
    }
}

/// What a terminal can do, as far as Ova has determined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Best available image tier.
    pub image: ImageTier,
    /// Whether inline video playback is practical.
    pub video: bool,
    /// Whether 24-bit color is available.
    pub truecolor: bool,
    /// Whether SGR mouse reporting can be used.
    pub mouse: bool,
    /// Whether Synchronized Output (DEC 2026) is honored.
    pub sync_output: bool,
}

impl Capabilities {
    /// The safe do-nothing baseline: used when stdout is not a terminal.
    #[must_use]
    pub const fn headless() -> Self {
        Self {
            image: ImageTier::None,
            video: false,
            truecolor: false,
            mouse: false,
            sync_output: false,
        }
    }

    /// Detect capabilities from environment variables alone.
    #[must_use]
    pub fn from_env(env: &TermEnv) -> Self {
        if !env.is_tty {
            return Self::headless();
        }
        let term = env.term.as_deref().unwrap_or("");
        if term == "dumb" {
            return Self::headless();
        }

        // Modern terminals are overwhelmingly truecolor; only a dumb/empty TERM
        // is treated as not. On a 256-color-only terminal, 24-bit SGR is
        // approximated by the emulator — acceptable degradation (ADR-0004).
        let truecolor = !term.is_empty()
            || env.colorterm.is_some()
            || env.term_program.is_some()
            || env.kitty_window_id.is_some()
            || env.wt_session.is_some();

        // Half-block is the baseline on any truecolor terminal; a detected
        // graphics protocol upgrades from there (and does not need truecolor).
        let base = if truecolor {
            ImageTier::HalfBlock
        } else {
            ImageTier::None
        };
        let image = base.max(graphics_tier(env, term));

        Self {
            image,
            video: image.can_video(),
            truecolor,
            mouse: true,
            sync_output: is_modern(env, term),
        }
    }

    /// Fold a probe result into the capabilities (strengthening, never
    /// weakening, what the environment suggested).
    pub fn apply_probe(&mut self, probe: &ProbeResult) {
        if let Some(sync) = probe.sync {
            self.sync_output = sync;
        }
        if probe.sixel {
            self.image = self.image.max(ImageTier::Sixel);
        }
        if probe.kitty_graphics {
            self.image = self.image.max(ImageTier::Kitty);
        }
        self.video = self.image.can_video();
    }
}

/// The subset of the environment that drives detection. Carried explicitly so
/// [`Capabilities::from_env`] is pure and unit-testable.
#[derive(Clone, Debug, Default)]
pub struct TermEnv {
    /// `TERM`.
    pub term: Option<String>,
    /// `COLORTERM`.
    pub colorterm: Option<String>,
    /// `TERM_PROGRAM`.
    pub term_program: Option<String>,
    /// `KITTY_WINDOW_ID` (presence implies kitty).
    pub kitty_window_id: Option<String>,
    /// `WT_SESSION` (presence implies Windows Terminal).
    pub wt_session: Option<String>,
    /// `WEZTERM_PANE` (presence implies WezTerm).
    pub wezterm_pane: Option<String>,
    /// `KONSOLE_VERSION` (presence implies Konsole).
    pub konsole_version: Option<String>,
    /// Whether stdout is a terminal.
    pub is_tty: bool,
}

impl TermEnv {
    /// Read the relevant variables from the current process environment.
    #[must_use]
    pub fn from_process() -> Self {
        let get = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
        Self {
            term: get("TERM"),
            colorterm: get("COLORTERM"),
            term_program: get("TERM_PROGRAM"),
            kitty_window_id: get("KITTY_WINDOW_ID"),
            wt_session: get("WT_SESSION"),
            wezterm_pane: get("WEZTERM_PANE"),
            konsole_version: get("KONSOLE_VERSION"),
            is_tty: crate::platform::is_tty(crate::platform::Stream::Stdout),
        }
    }
}

/// The graphics protocol implied by the environment, or [`ImageTier::None`] for
/// "no upgrade beyond the baseline".
fn graphics_tier(env: &TermEnv, term: &str) -> ImageTier {
    if env.kitty_window_id.is_some() || env.wezterm_pane.is_some() {
        return ImageTier::Kitty;
    }
    match env.term_program.as_deref() {
        // WezTerm and Ghostty implement the kitty graphics protocol.
        Some("WezTerm" | "ghostty" | "Ghostty") => return ImageTier::Kitty,
        Some("iTerm.app") => return ImageTier::Iterm2,
        _ => {}
    }
    if term.contains("kitty") || term.contains("ghostty") {
        return ImageTier::Kitty;
    }
    // Sixel-capable families.
    if env.wt_session.is_some() || env.konsole_version.is_some() {
        return ImageTier::Sixel;
    }
    if term.starts_with("foot") || term.contains("sixel") {
        return ImageTier::Sixel;
    }
    ImageTier::None
}

/// Whether the terminal is a modern one known to honor DEC 2026 (best-effort;
/// the probe refines this).
fn is_modern(env: &TermEnv, term: &str) -> bool {
    if env.kitty_window_id.is_some()
        || env.wezterm_pane.is_some()
        || env.wt_session.is_some()
        || env.konsole_version.is_some()
    {
        return true;
    }
    if let Some(prog) = env.term_program.as_deref() {
        if matches!(
            prog,
            "WezTerm" | "ghostty" | "Ghostty" | "iTerm.app" | "vscode"
        ) {
            return true;
        }
    }
    const MODERN: [&str; 6] = [
        "kitty",
        "ghostty",
        "foot",
        "alacritty",
        "contour",
        "wezterm",
    ];
    MODERN.iter().any(|m| term.contains(m))
}

/// Parsed results of the capability probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProbeResult {
    /// The DA1 (Primary Device Attributes) reply was seen — the probe is done.
    pub da1_seen: bool,
    /// DA1 advertised sixel support (attribute `4`).
    pub sixel: bool,
    /// DECRPM reported whether DEC 2026 is recognized (`Some`) and how.
    pub sync: Option<bool>,
    /// The kitty graphics query was answered `OK`.
    pub kitty_graphics: bool,
    /// Text-area size in pixels `(width, height)`, from XTWINOPS report `4;H;W`.
    pub text_area_px: Option<(u16, u16)>,
    /// Text-area size in cells `(cols, rows)`, from XTWINOPS report `8;rows;cols`.
    pub text_area_cells: Option<(u16, u16)>,
    /// Pixel size of one cell `(w, h)`, derived from the two reports above.
    pub cell_px: Option<(u16, u16)>,
}

/// Parse a buffer of terminal replies. Tolerant of interleaving and of partial
/// trailing sequences (which are simply ignored).
#[must_use]
pub fn parse_probe(bytes: &[u8]) -> ProbeResult {
    let mut res = ProbeResult::default();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b || i + 1 >= bytes.len() {
            i += 1;
            continue;
        }
        match bytes[i + 1] {
            b'[' => {
                // CSI: params/intermediates until a final byte 0x40..=0x7e.
                let start = i + 2;
                let mut j = start;
                while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                if j >= bytes.len() {
                    break; // incomplete — stop
                }
                handle_csi(&bytes[start..j], bytes[j], &mut res);
                i = j + 1;
            }
            b'_' => {
                // APC (kitty graphics replies): until BEL or ST (ESC \).
                let start = i + 2;
                let mut j = start;
                let mut term = None;
                while j < bytes.len() {
                    if bytes[j] == 0x07 {
                        term = Some((j, j + 1));
                        break;
                    }
                    if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                        term = Some((j, j + 2));
                        break;
                    }
                    j += 1;
                }
                match term {
                    Some((end, next)) => {
                        let content = &bytes[start..end];
                        if content.first() == Some(&b'G') && contains_subslice(content, b"OK") {
                            res.kitty_graphics = true;
                        }
                        i = next;
                    }
                    None => break,
                }
            }
            _ => i += 1,
        }
    }
    // Derive per-cell pixels once both window reports are in.
    if let (Some((w, h)), Some((c, r))) = (res.text_area_px, res.text_area_cells) {
        if c > 0 && r > 0 {
            res.cell_px = Some((w / c, h / r));
        }
    }
    res
}

fn handle_csi(params: &[u8], final_byte: u8, res: &mut ProbeResult) {
    match final_byte {
        // Primary Device Attributes reply: `?<attrs>c`.
        b'c' if params.first() == Some(&b'?') => {
            res.da1_seen = true;
            for field in params[1..].split(|&b| b == b';') {
                if field == b"4" {
                    res.sixel = true;
                }
            }
        }
        // DECRPM reply: `?<mode>;<value>$y`.
        b'y' if params.first() == Some(&b'?') => {
            let body = params[1..].strip_suffix(b"$").unwrap_or(&params[1..]);
            let mut it = body.split(|&b| b == b';');
            let mode = it.next().and_then(parse_ascii_u32);
            let value = it.next().and_then(parse_ascii_u32);
            if mode == Some(2026) {
                // 0 = not recognized; 1/2/3/4 = recognized.
                res.sync = Some(value.is_some_and(|v| v != 0));
            }
        }
        // XTWINOPS report: `4;H;W` (pixels) or `8;rows;cols` (cells). No `?`.
        b't' => {
            let mut it = params.split(|&b| b == b';');
            let kind = it.next().and_then(parse_ascii_u32);
            let a = it.next().and_then(parse_ascii_u32);
            let b = it.next().and_then(parse_ascii_u32);
            match (kind, a, b) {
                (Some(4), Some(h), Some(w)) => {
                    res.text_area_px = Some((w as u16, h as u16));
                }
                (Some(8), Some(r), Some(c)) => {
                    res.text_area_cells = Some((c as u16, r as u16));
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut n: u32 = 0;
    for &b in bytes {
        let d = b.checked_sub(b'0').filter(|d| *d <= 9)?;
        n = n.checked_mul(10)?.checked_add(u32::from(d))?;
    }
    Some(n)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return needle.is_empty();
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tty_env() -> TermEnv {
        TermEnv {
            is_tty: true,
            term: Some("xterm-256color".into()),
            ..TermEnv::default()
        }
    }

    #[test]
    fn non_tty_is_headless() {
        let env = TermEnv {
            is_tty: false,
            ..TermEnv::default()
        };
        assert_eq!(Capabilities::from_env(&env), Capabilities::headless());
    }

    #[test]
    fn dumb_terminal_is_headless() {
        let env = TermEnv {
            is_tty: true,
            term: Some("dumb".into()),
            ..TermEnv::default()
        };
        assert_eq!(Capabilities::from_env(&env).image, ImageTier::None);
    }

    #[test]
    fn plain_terminal_gets_halfblock_baseline() {
        let caps = Capabilities::from_env(&tty_env());
        assert_eq!(caps.image, ImageTier::HalfBlock);
        assert!(caps.truecolor);
        assert!(!caps.video); // half-block is not a video tier
    }

    #[test]
    fn kitty_detected_by_env() {
        let env = TermEnv {
            kitty_window_id: Some("1".into()),
            ..tty_env()
        };
        let caps = Capabilities::from_env(&env);
        assert_eq!(caps.image, ImageTier::Kitty);
        assert!(caps.video);
    }

    #[test]
    fn windows_terminal_gets_sixel() {
        let env = TermEnv {
            wt_session: Some("abc".into()),
            term: Some("xterm-256color".into()),
            ..tty_env()
        };
        assert_eq!(Capabilities::from_env(&env).image, ImageTier::Sixel);
    }

    #[test]
    fn iterm_detected_by_program() {
        let env = TermEnv {
            term_program: Some("iTerm.app".into()),
            ..tty_env()
        };
        assert_eq!(Capabilities::from_env(&env).image, ImageTier::Iterm2);
    }

    #[test]
    fn probe_upgrades_sixel_and_sets_sync() {
        let mut caps = Capabilities::from_env(&tty_env());
        assert_eq!(caps.image, ImageTier::HalfBlock);
        let probe = parse_probe(b"\x1b[?62;4;22c");
        assert!(probe.da1_seen);
        assert!(probe.sixel);
        caps.apply_probe(&probe);
        assert_eq!(caps.image, ImageTier::Sixel);
        assert!(caps.video);
    }

    #[test]
    fn probe_does_not_downgrade_kitty() {
        let env = TermEnv {
            kitty_window_id: Some("1".into()),
            ..tty_env()
        };
        let mut caps = Capabilities::from_env(&env);
        // A DA1 reply with no sixel attribute must not reduce kitty.
        caps.apply_probe(&parse_probe(b"\x1b[?62c"));
        assert_eq!(caps.image, ImageTier::Kitty);
    }

    #[test]
    fn parse_decrpm_sync() {
        assert_eq!(parse_probe(b"\x1b[?2026;1$y").sync, Some(true));
        assert_eq!(parse_probe(b"\x1b[?2026;2$y").sync, Some(true));
        assert_eq!(parse_probe(b"\x1b[?2026;0$y").sync, Some(false));
        // Unrelated mode leaves sync unknown.
        assert_eq!(parse_probe(b"\x1b[?1049;1$y").sync, None);
    }

    #[test]
    fn parse_combined_stream() {
        // DECRPM then DA1, as the real probe would receive them.
        let res = parse_probe(b"\x1b[?2026;2$y\x1b[?62;4;6;22c");
        assert_eq!(res.sync, Some(true));
        assert!(res.sixel);
        assert!(res.da1_seen);
    }

    #[test]
    fn parse_kitty_graphics_ok() {
        let res = parse_probe(b"\x1b_Gi=31;OK\x1b\\");
        assert!(res.kitty_graphics);
    }

    #[test]
    fn parse_window_reports_derive_cell_size() {
        // Text area 800x480 px over 80x24 cells → 10x20 px per cell.
        let res = parse_probe(b"\x1b[4;480;800t\x1b[8;24;80t");
        assert_eq!(res.text_area_px, Some((800, 480)));
        assert_eq!(res.text_area_cells, Some((80, 24)));
        assert_eq!(res.cell_px, Some((10, 20)));
    }

    #[test]
    fn parse_window_report_pixels_only_has_no_cell_size() {
        let res = parse_probe(b"\x1b[4;480;800t");
        assert_eq!(res.text_area_px, Some((800, 480)));
        assert_eq!(res.cell_px, None);
    }

    #[test]
    fn full_probe_stream_parses_everything() {
        // DECRPM, both window reports, kitty OK, then DA1 with sixel.
        let res = parse_probe(
            b"\x1b[?2026;2$y\x1b[4;480;800t\x1b[8;24;80t\x1b_Gi=31;OK\x1b\\\x1b[?62;4c",
        );
        assert_eq!(res.sync, Some(true));
        assert_eq!(res.cell_px, Some((10, 20)));
        assert!(res.kitty_graphics);
        assert!(res.sixel);
        assert!(res.da1_seen);
    }

    #[test]
    fn parse_ignores_incomplete_tail() {
        // A truncated CSI at the end must not panic or false-positive.
        let res = parse_probe(b"\x1b[?2026;1$y\x1b[?62;4");
        assert_eq!(res.sync, Some(true));
        assert!(!res.sixel); // the DA1 never finished
        assert!(!res.da1_seen);
    }
}
