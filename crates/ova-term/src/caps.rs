//! Terminal capability detection.
//!
//! The terminal is asked, in standard ways, what it can do ([`QUERIES`], whose
//! answers [`parse_probe`] understands). Every real terminal answers the last
//! question, so that waiting for it tells when all has been said. The answers
//! are then the truth: environment variables ([`TermEnv`]) go through `ssh` and
//! `tmux` where graphics may not, and only serve when nothing is answered.
//!
//! The probe *I/O* lives in [`crate::terminal`]; the parsing here is pure and
//! tested. See docs/DECISIONS.md (ADR-0005).

/// The questions, the last being the one every terminal answers: synchronized
/// output, size in pixels of a cell and of the whole, in cells of the whole,
/// name, keyboard protocol, largest sixel picture, kitty graphics, whether all is
/// well, primary attributes.
pub(crate) const QUERIES: &[u8] = b"\x1b[?2026$p\x1b[16t\x1b[14t\x1b[18t\x1b[>q\x1b[?u\
    \x1b[?2;4;0S\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[5n\x1b[c";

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
            ImageTier::None => "aucune",
            ImageTier::HalfBlock => "blocs",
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

    /// Whether inline video is worth showing. Even half-blocks are enough to
    /// recognise a face.
    #[must_use]
    pub const fn can_video(self) -> bool {
        self.can_image()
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
    /// Whether all key combinations can be told apart (kitty keyboard protocol).
    pub keyboard: bool,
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
            keyboard: false,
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

        // Modern terminals are overwhelmingly truecolor, but rarely say so
        // through ssh. Two still in use are known not to be (ADR-0004).
        let limited = (term.starts_with("screen") && !env.tmux)
            || env.term_program.as_deref() == Some("Apple_Terminal");
        let truecolor = match env.colorterm.as_deref() {
            Some("truecolor" | "24bit") => true,
            _ => !limited && !term.is_empty() || env.wt_session.is_some(),
        };

        // Half-blocks are the baseline: 256 colours are enough for them.
        let image = ImageTier::HalfBlock.max(graphics_tier(env, term));

        Self {
            image,
            video: image.can_video(),
            truecolor,
            mouse: true,
            sync_output: is_modern(env, term),
            keyboard: false,
        }
    }

    /// Correct what the environment suggested by what the terminal said.
    pub fn apply_probe(&mut self, probe: &ProbeResult) {
        if let Some(sync) = probe.sync {
            self.sync_output = sync;
        }
        self.keyboard = probe.keyboard;
        let name = probe.name.as_deref().unwrap_or("");
        let iterm2 = self.image == ImageTier::Iterm2
            || name.starts_with("iTerm2")
            || name.starts_with("mintty");
        let said = if probe.kitty_graphics {
            ImageTier::Kitty
        } else if iterm2 && !name.starts_with("tmux") {
            ImageTier::Iterm2
        } else if probe.sixel {
            ImageTier::Sixel
        } else {
            ImageTier::HalfBlock
        };
        if self.image.can_image() {
            // Without the last answer, others may be missing too.
            self.image = if probe.da1_seen {
                said
            } else {
                said.max(self.image)
            };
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
    /// Whether `TMUX` is set: the variables above describe the terminal around
    /// tmux, which does not let graphics through.
    pub tmux: bool,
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
            tmux: get("TMUX").is_some(),
            is_tty: crate::platform::is_tty(crate::platform::Stream::Stdout),
        }
    }
}

/// The graphics protocol implied by the environment, or [`ImageTier::None`] for
/// "no upgrade beyond the baseline".
fn graphics_tier(env: &TermEnv, term: &str) -> ImageTier {
    if env.tmux {
        return ImageTier::None;
    }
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
    /// Pixel size of one cell `(w, h)`, from XTWINOPS report `6;h;w` or derived
    /// from the two reports above.
    pub cell_px: Option<(u16, u16)>,
    /// The kitty keyboard protocol is understood.
    pub keyboard: bool,
    /// The largest sixel picture, in pixels (XTSMGRAPHICS).
    pub sixel_max: Option<(u32, u32)>,
    /// The terminal says when it is done with what came before the question.
    pub settles: bool,
    /// The terminal's name and version (XTVERSION).
    pub name: Option<String>,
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
            kind @ (b'_' | b'P') => {
                // APC (kitty graphics) and DCS (name): until BEL or ST (ESC \).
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
                        if kind == b'P' {
                            if let Some(name) = content.strip_prefix(b">|") {
                                res.name = Some(String::from_utf8_lossy(name).into_owned());
                            }
                        } else if content.first() == Some(&b'G')
                            && contains_subslice(content, b"OK")
                        {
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
    if let (None, Some((w, h)), Some((c, r))) = (res.cell_px, res.text_area_px, res.text_area_cells)
    {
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
        b'u' if params.first() == Some(&b'?') => res.keyboard = true,
        b'n' if params == b"0" => res.settles = true,
        // Largest sixel picture: `?2;0;<width>;<height>S`; anything but 0 in the
        // second place is a refusal.
        b'S' => {
            let mut size = params
                .strip_prefix(b"?2;0;")
                .unwrap_or(b"")
                .split(|&b| b == b';');
            let mut next = || size.next().and_then(parse_ascii_u32).filter(|n| *n > 0);
            if let (Some(w), Some(h)) = (next(), next()) {
                res.sixel_max = Some((w, h));
            }
        }
        // XTWINOPS report: `4;H;W` (pixels), `6;h;w` (pixels of a cell) or
        // `8;rows;cols` (cells). No `?`.
        b't' => {
            let mut it = params.split(|&b| b == b';');
            let kind = it.next().and_then(parse_ascii_u32);
            let a = it.next().and_then(parse_ascii_u32);
            let b = it.next().and_then(parse_ascii_u32);
            match (kind, a, b) {
                (Some(4), Some(h), Some(w)) => {
                    res.text_area_px = Some((w as u16, h as u16));
                }
                (Some(6), Some(h), Some(w)) if h > 0 && w > 0 => {
                    res.cell_px = Some((w as u16, h as u16));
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
        assert!(caps.truecolor && caps.video);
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
    fn colours_are_assumed_except_where_known_missing() {
        let with = |term: &str, change: fn(&mut TermEnv)| {
            let mut env = TermEnv {
                term: Some(term.into()),
                ..tty_env()
            };
            change(&mut env);
            Capabilities::from_env(&env).truecolor
        };
        assert!(with("xterm-256color", |_| {}));
        assert!(with("screen-256color", |e| e.tmux = true));
        assert!(!with("screen.xterm-256color", |_| {}));
        assert!(with("screen", |e| e.colorterm = Some("truecolor".into())));
        assert!(!with("xterm-256color", |e| {
            e.term_program = Some("Apple_Terminal".into());
        }));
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
    fn what_the_terminal_says_wins_over_the_environment() {
        let env = TermEnv {
            kitty_window_id: Some("1".into()),
            ..tty_env()
        };
        // Inside tmux, inside kitty: pictures do not get through.
        let mut caps = Capabilities::from_env(&env);
        caps.apply_probe(&parse_probe(b"\x1bP>|tmux 3.4\x1b\\\x1b[?62c"));
        assert_eq!(caps.image, ImageTier::HalfBlock);
        let mut caps = Capabilities::from_env(&TermEnv {
            tmux: true,
            ..env.clone()
        });
        caps.apply_probe(&ProbeResult::default());
        assert_eq!(caps.image, ImageTier::HalfBlock);
        // No answer at all, on a slow link: the environment is all there is.
        let mut caps = Capabilities::from_env(&env);
        caps.apply_probe(&ProbeResult::default());
        assert_eq!(caps.image, ImageTier::Kitty);
    }

    #[test]
    fn names_tell_what_cannot_be_asked() {
        let mut caps = Capabilities::from_env(&tty_env());
        let probe = parse_probe(b"\x1bP>|iTerm2 3.5.0\x1b\\\x1b[?1u\x1b[6;18;9t\x1b[?62;4c");
        assert_eq!(probe.name.as_deref(), Some("iTerm2 3.5.0"));
        assert_eq!(probe.cell_px, Some((9, 18)));
        caps.apply_probe(&probe);
        assert_eq!(caps.image, ImageTier::Iterm2);
        assert!(caps.keyboard);
    }

    #[test]
    fn a_pipe_shows_nothing_whatever_is_answered() {
        let mut caps = Capabilities::headless();
        caps.apply_probe(&parse_probe(b"\x1b[?62;4c"));
        assert_eq!(caps.image, ImageTier::None);
    }

    #[test]
    fn parse_decrpm_sync() {
        let said = parse_probe(b"\x1b[?2;0;1000;800S\x1b[0n");
        assert_eq!((said.sixel_max, said.settles), (Some((1000, 800)), true));
        // xterm, when it does not draw sixels: refused.
        assert_eq!(parse_probe(b"\x1b[?2;3S").sixel_max, None);
        assert_eq!(parse_probe(b"\x1b[?2;0;0;9S").sixel_max, None);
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
