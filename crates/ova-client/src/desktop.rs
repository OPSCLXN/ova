//! What is asked of the desktop around the terminal, when there is one.
//!
//! All of it is a convenience: if it does not work, nothing breaks.

use std::io::Write;
use std::process::{Command, Stdio};

/// Run a program without a word, giving it these bytes if any. `false` if there
/// is no such program.
fn run(program: &str, args: &[&str], input: Option<Vec<u8>>) -> bool {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let child = Command::new(program)
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    // Some of them stay for a while: not our business, but for their end.
    std::thread::spawn(move || {
        if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
            let _ = stdin.write_all(&bytes);
        }
        let _ = child.wait();
    });
    true
}

fn set(variable: &str) -> bool {
    std::env::var_os(variable).is_some_and(|v| !v.is_empty())
}

/// Put a text in the clipboard, for terminals that do not do it themselves.
pub fn copy(text: &str) {
    // Through ssh the clipboard is at the other end: only the terminal can.
    if set("SSH_CONNECTION") || set("SSH_TTY") {
        return;
    }
    let mut bytes = text.as_bytes().to_vec();
    let programs: &[(&str, &[&str])] = if cfg!(windows) {
        // It wants UTF-16, and knows it by its mark.
        let utf16 = text.encode_utf16().flat_map(u16::to_le_bytes);
        bytes = [0xff, 0xfe].into_iter().chain(utf16).collect();
        &[("clip.exe", &[])]
    } else if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if set("WAYLAND_DISPLAY") {
        &[("wl-copy", &[])]
    } else if set("DISPLAY") {
        &[
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    } else {
        &[]
    };
    for (program, args) in programs {
        if run(program, args, Some(bytes.clone())) {
            return;
        }
    }
}

/// What to type to install `ffmpeg`, going by what a Linux system says of itself in
/// `/etc/os-release`.
fn ffmpeg_command(os_release: &str) -> Option<&'static str> {
    let value = |key: &str| {
        let of = |l: &'_ str| {
            l.trim()
                .strip_prefix(key)?
                .strip_prefix('=')
                .map(str::to_string)
        };
        os_release.lines().find_map(of).unwrap_or_default()
    };
    // Its own name, then those of the systems it is made from.
    let names = format!("{} {}", value("ID"), value("ID_LIKE")).replace(['"', '\''], "");
    let command = |name: &str| {
        Some(match name {
            "debian" | "ubuntu" => "sudo apt install ffmpeg",
            "arch" => "sudo pacman -S ffmpeg",
            "fedora" => "sudo dnf install ffmpeg-free",
            "suse" | "opensuse" => "sudo zypper install ffmpeg",
            "alpine" => "sudo apk add ffmpeg",
            _ => return None,
        })
    };
    names.split_whitespace().find_map(command)
}

/// How to get the program that plays what is not played here.
pub fn how_to_get_ffmpeg() -> String {
    if cfg!(windows) {
        return "Pour l'installer : winget install Gyan.FFmpeg, puis rouvrez votre terminal."
            .into();
    }
    let system = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    match ffmpeg_command(&system) {
        Some(command) => format!("Pour l'installer : {command}, puis rouvrez ce fichier."),
        None => "Installez-le, puis rouvrez ce fichier.".into(),
    }
}

/// Whether a link can be given to the browser: a web page, and nothing the
/// system could take for a file or a command.
fn is_web(url: &str) -> bool {
    let known = url.starts_with("https://") || url.starts_with("http://");
    known
        && !url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '"')
}

/// Open a web page in the browser.
pub fn open(url: &str) {
    if !is_web(url) {
        return;
    }
    if cfg!(windows) {
        run("rundll32.exe", &["url.dll,FileProtocolHandler", url], None);
    } else if cfg!(target_os = "macos") {
        run("open", &[url], None);
    } else {
        run("xdg-open", &[url], None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_installs_programs_its_own_way() {
        for (system, command) in [
            ("NAME=\"Debian GNU/Linux\"\nID=debian\n", "apt"),
            ("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n", "apt"),
            ("ID=manjaro\nID_LIKE=arch\n", "pacman"),
            (
                "ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"",
                "zypper",
            ),
            ("ID=nobara\nID_LIKE='fedora'", "dnf"),
        ] {
            let found = ffmpeg_command(system).unwrap_or_default();
            assert!(found.contains(command), "{system}: {found}");
        }
        assert_eq!(ffmpeg_command("ID=plan9"), None);
        assert_eq!(ffmpeg_command(""), None);
        assert!(how_to_get_ffmpeg().contains("nstalle"));
    }

    #[test]
    fn only_web_pages_are_opened() {
        assert!(is_web("https://exemple.fr/a?b=c&d=é"));
        assert!(is_web("http://exemple.fr"));
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://a b",
            "https://a\" & calc",
            "smb://x",
            "-version",
            "",
        ] {
            assert!(!is_web(url), "{url}");
        }
    }
}
