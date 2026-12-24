//! Files that are not read here: `ffmpeg` does it, if it is installed.
//!
//! It is another program, not a part of this one: whatever a file does to it, this
//! program goes on. It is only given files that begin like something known, is told
//! what they are rather than left to guess, and may open nothing else: some formats are
//! lists of other files, or of addresses on the network.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::film::JERK;
use super::{Music, Picture, Pictures, Tags};
use crate::video::{Colours, Matrix, Yuv};
use crate::voice::SAMPLE_RATE;
use crate::MediaError;

/// What to say when it is not there.
pub const PROGRAM: &str = "ffmpeg";

/// Most pictures a second: terminals do not show more.
const FASTEST: (u32, u32) = (30, 1);

/// Going forward by more than this is a jump.
const FAR: Duration = Duration::from_secs(4);

/// What `ffmpeg` calls the kind of file that begins like this.
#[must_use]
pub fn kind_of(head: &[u8]) -> Option<&'static str> {
    let at = |i: usize, what: &[u8]| head.get(i..).is_some_and(|h| h.starts_with(what));
    let starts = |what: &[u8]| at(0, what);
    let in_steps = |first: usize, step: usize| {
        let mut marks = (0..3).map(|i| head.get(first + i * step));
        marks.all(|b| b == Some(&0x47))
    };
    Some(match head {
        _ if [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip"]
            .iter()
            .any(|k| at(4, *k)) =>
        {
            "mov"
        }
        _ if starts(b"\x1A\x45\xDF\xA3") => "matroska",
        _ if starts(b"RIFF") && at(8, b"AVI ") => "avi",
        _ if starts(b"RIFF") && at(8, b"WAVE") => "wav",
        _ if starts(b"OggS") => "ogg",
        _ if starts(b"FLV\x01") => "flv",
        _ if starts(b"\x30\x26\xB2\x75\x8E\x66\xCF\x11") => "asf",
        _ if starts(b"\x00\x00\x01\xBA") => "mpeg",
        _ if starts(b"\x00\x00\x01\xB3") => "mpegvideo",
        _ if in_steps(0, 188) || in_steps(4, 192) => "mpegts",
        _ if starts(b"fLaC") => "flac",
        _ if starts(b"#!AMR") => "amr",
        _ if starts(b"FORM") && at(8, b"AIF") => "aiff",
        _ if starts(b"caff") => "caf",
        _ if starts(b"wvPk") => "wv",
        _ if starts(b"MAC ") => "ape",
        [0xFF, 0xF1 | 0xF9, ..] => "aac",
        [b'I', b'D', b'3', ..] | [0xFF, 0xE0..=0xFF, ..] => "mp3",
        _ => return None,
    })
}

/// Programs at work, so that they can be stopped while something waits for them.
#[derive(Debug, Clone, Default)]
pub struct Leash(Arc<Mutex<Held>>);

#[derive(Debug, Default)]
struct Held {
    closed: bool,
    children: Vec<Arc<Mutex<Child>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Leash {
    /// Stop all of them.
    pub fn pull(&self) {
        for child in lock(&self.0).children.drain(..) {
            let _ = lock(&child).kill();
        }
    }

    /// Stop all of them, and let no other begin.
    pub fn close(&self) {
        lock(&self.0).closed = true;
        self.pull();
    }
}

/// A program at work, until this is dropped.
#[derive(Debug)]
struct Program {
    child: Arc<Mutex<Child>>,
    says: BufReader<ChildStdout>,
    leash: Leash,
}

impl Program {
    fn start(name: &str, arguments: &[OsString], leash: &Leash) -> Result<Self, MediaError> {
        let mut command = Command::new(name);
        command
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(NO_WINDOW);
        }
        let mut held = lock(&leash.0);
        if held.closed {
            return Err(MediaError::Decode("arrêté".into()));
        }
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => MediaError::Unsupported(PROGRAM),
            _ => MediaError::Io(e),
        })?;
        let says = child.stdout.take();
        let says = says.ok_or_else(|| MediaError::Decode("ffmpeg ne répond pas".into()))?;
        let child = Arc::new(Mutex::new(child));
        held.children.push(child.clone());
        drop(held);
        Ok(Self {
            child,
            says: BufReader::with_capacity(1 << 16, says),
            leash: leash.clone(),
        })
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let mut held = lock(&self.leash.0);
        held.children.retain(|c| !Arc::ptr_eq(c, &self.child));
        drop(held);
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// What is common to all uses: be quiet, and open this file and nothing else.
fn beginning(path: &Path, kind: &str, from: Duration) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = ["-v", "error", "-protocol_whitelist", "file", "-f", kind]
        .map(Into::into)
        .to_vec();
    if !from.is_zero() {
        arguments.push("-ss".into());
        arguments.push(format!("{:.6}", from.as_secs_f64()).into());
    }
    let mut input = OsString::from("file:");
    input.push(path);
    arguments.extend(["-i".into(), input]);
    arguments
}

/// A file as `ffprobe` sees it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outside {
    path: PathBuf,
    kind: &'static str,
    /// Whether it has a film, besides the cover of a song.
    pub has_film: bool,
    /// Whether it has a sound.
    pub has_sound: bool,
    /// How long it lasts, if it says so.
    pub length: Option<Duration>,
    /// What it says of itself.
    pub tags: Tags,
    /// Pictures a second: so many in so many seconds.
    rate: (u32, u32),
    matrix: Option<Matrix>,
}

impl Outside {
    /// Ask what is in this file.
    ///
    /// # Errors
    /// [`MediaError::Unsupported`] if the program is not installed;
    /// [`MediaError::Decode`] if it makes nothing of this file.
    pub fn look(path: &Path, leash: &Leash) -> Result<Self, MediaError> {
        let unknown = || MediaError::Decode("format inconnu".into());
        let mut head = Vec::new();
        std::fs::File::open(path)?
            .take(600)
            .read_to_end(&mut head)?;
        let kind = kind_of(&head).ok_or_else(unknown)?;
        let mut arguments = beginning(path, kind, Duration::ZERO);
        arguments.extend(
            [
                "-show_entries",
                "stream=index,codec_type,avg_frame_rate,color_space\
                 :stream_disposition=attached_pic:format=duration:format_tags=title,artist",
                "-of",
                "flat",
            ]
            .map(Into::into),
        );
        let mut program = Program::start("ffprobe", &arguments, leash)?;
        let mut said = Vec::new();
        let mut says = program.says.by_ref().take(1 << 20);
        says.read_to_end(&mut said)?;
        let mut found = Self::read(&String::from_utf8_lossy(&said));
        if !found.has_film && !found.has_sound {
            return Err(unknown());
        }
        found.path = path.to_path_buf();
        found.kind = kind;
        Ok(found)
    }

    /// Understand lines such as `streams.stream.0.codec_type="video"`.
    fn read(said: &str) -> Self {
        #[derive(Default)]
        struct Stream {
            film: bool,
            sound: bool,
            cover: bool,
            rate: Option<(u32, u32)>,
            matrix: Option<Matrix>,
        }
        let mut found = Self {
            rate: FASTEST,
            ..Self::default()
        };
        let mut streams = std::collections::BTreeMap::<u32, Stream>::new();
        for line in said.lines() {
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            let value = unquote(value);
            if let Some(rest) = name.strip_prefix("streams.stream.") {
                let Some((number, name)) = rest.split_once('.') else {
                    continue;
                };
                let stream = streams.entry(number.parse().unwrap_or(0)).or_default();
                match name {
                    "codec_type" => {
                        stream.film = value == "video";
                        stream.sound = value == "audio";
                    }
                    "avg_frame_rate" => stream.rate = read_rate(&value),
                    "color_space" => {
                        stream.matrix = match value.as_str() {
                            "bt709" | "bt2020nc" | "bt2020c" => Some(Matrix::Bt709),
                            "smpte170m" | "bt470bg" | "fcc" | "gbr" => Some(Matrix::Bt601),
                            _ => None,
                        };
                    }
                    "disposition.attached_pic" => stream.cover = value == "1",
                    _ => {}
                }
                continue;
            }
            match name {
                "format.duration" => {
                    let seconds = value.parse().unwrap_or(0.0);
                    let length = Duration::try_from_secs_f64(seconds).ok();
                    found.length = length.filter(|l| !l.is_zero());
                }
                "format.tags.title" => found.tags.title = Some(value),
                "format.tags.artist" => found.tags.artist = Some(value),
                _ => {}
            }
        }
        found.has_sound = streams.values().any(|s| s.sound);
        if let Some(film) = streams.values().find(|s| s.film && !s.cover) {
            found.has_film = true;
            found.matrix = film.matrix;
            // Not faster than what terminals show.
            let slower = |(a, b): &(u32, u32)| u64::from(*a) < u64::from(*b) * 30;
            found.rate = film.rate.filter(slower).unwrap_or(FASTEST);
        }
        found
    }

    /// Its film.
    ///
    /// # Errors
    /// If the program makes nothing of it.
    pub fn film(self, leash: &Leash) -> Result<OutsideFilm, MediaError> {
        let mut film = OutsideFilm {
            file: self,
            leash: leash.clone(),
            running: None,
            begun: Duration::ZERO,
            count: 0,
            size: (0, 0),
            first: None,
            given: None,
            end: None,
        };
        film.start(Duration::ZERO)?;
        film.first = film.next(Duration::ZERO)?;
        film.given = None;
        if film.first.is_none() {
            return Err(MediaError::Decode("film sans image".into()));
        }
        Ok(film)
    }

    /// Its sound.
    ///
    /// # Errors
    /// If the program makes nothing of it.
    pub fn music(self, leash: &Leash) -> Result<OutsideMusic, MediaError> {
        let mut music = OutsideMusic {
            file: self,
            leash: leash.clone(),
            running: None,
            first: Vec::new(),
        };
        music.start(Duration::ZERO)?;
        let mut first = Vec::new();
        if !music.next(&mut first)? {
            return Err(MediaError::Decode("son illisible".into()));
        }
        music.first = first;
        Ok(music)
    }
}

/// What is between quotes.
fn unquote(value: &str) -> String {
    let value = value.trim();
    let inside = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
    let Some(inside) = inside else {
        return value.to_string();
    };
    let mut out = String::new();
    let mut chars = inside.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next().map(|c| match c {
                'n' | 'r' | 't' => ' ',
                c => c,
            })),
            c => out.push(c),
        }
    }
    out
}

fn read_rate(text: &str) -> Option<(u32, u32)> {
    let (a, b) = text.split_once(['/', ':'])?;
    let (a, b) = (a.parse().ok()?, b.parse().ok()?);
    (a > 0 && b > 0).then_some((a, b))
}

/// A film that `ffmpeg` decompresses.
#[derive(Debug)]
pub struct OutsideFilm {
    file: Outside,
    leash: Leash,
    running: Option<Program>,
    /// Where it was told to begin, and pictures received since.
    begun: Duration,
    count: u32,
    size: (u32, u32),
    /// One received already.
    first: Option<Picture>,
    /// When the last one given back is shown, unless there was a jump since.
    given: Option<Duration>,
    /// When it is over, once that is known.
    end: Option<Duration>,
}

impl OutsideFilm {
    fn start(&mut self, from: Duration) -> Result<(), MediaError> {
        self.running = None;
        self.first = None;
        self.given = None;
        (self.begun, self.count) = (from, 0);
        let (a, b) = self.file.rate;
        // Pixels as they are shown, which is as squares; not more than terminals show.
        let less = "min(1,min(1920/(iw*sar),1080/ih))";
        let filter = format!(
            "fps=fps={a}/{b}:start_time=0,scale=w='max(2,trunc(iw*sar*{less}/2)*2)'\
             :h='max(2,trunc(ih*{less}/2)*2)':out_range=tv,setsar=1,format=yuv420p"
        );
        let mut arguments = vec![OsString::from("-nostdin")];
        arguments.extend(beginning(&self.file.path, self.file.kind, from));
        arguments.extend(["-map", "0:V:0", "-an", "-sn", "-dn", "-vf", &filter].map(Into::into));
        arguments.extend(["-f", "yuv4mpegpipe", "pipe:1"].map(Into::into));
        let mut program = Program::start("ffmpeg", &arguments, &self.leash)?;
        self.size = read_head(&mut program.says)?;
        self.running = Some(program);
        Ok(())
    }

    /// When the next picture is shown.
    fn at(&self) -> Duration {
        let (a, b) = self.file.rate;
        self.begun + Duration::from_secs(1) * self.count.saturating_mul(b) / a.max(1)
    }
}

/// A line that ends a long way before a file could keep one waiting.
fn read_line(from: &mut impl BufRead) -> Result<String, MediaError> {
    let mut line = Vec::new();
    from.by_ref().take(4096).read_until(b'\n', &mut line)?;
    Ok(String::from_utf8_lossy(&line).trim_end().to_string())
}

/// Read what comes before the pictures: their size.
fn read_head(from: &mut impl BufRead) -> Result<(u32, u32), MediaError> {
    let line = read_line(from)?;
    let mut words = line.split(' ');
    let is_known = words.next() == Some("YUV4MPEG2");
    let (mut width, mut height) = (0, 0);
    for word in words {
        match word.split_at_checked(1) {
            Some(("W", n)) => width = n.parse().unwrap_or(0),
            Some(("H", n)) => height = n.parse().unwrap_or(0),
            _ => {}
        }
    }
    if !is_known || !(2..=1920).contains(&width) || !(2..=1920).contains(&height) {
        return Err(MediaError::Decode("ffmpeg ne lit pas ces images".into()));
    }
    Ok((width, height))
}

/// Read a picture. `None` when there are no more.
fn read_picture(from: &mut impl BufRead, size: usize) -> Result<Option<Vec<u8>>, MediaError> {
    if !read_line(from)?.starts_with("FRAME") {
        return Ok(None);
    }
    let mut data = Vec::with_capacity(size);
    from.by_ref().take(size as u64).read_to_end(&mut data)?;
    Ok((data.len() == size).then_some(data))
}

impl Pictures for OutsideFilm {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn colours(&self) -> Colours {
        let usual = Matrix::usual_for(self.size.0 * self.size.1);
        self.file.matrix.unwrap_or(usual).into()
    }

    fn next(&mut self, from: Duration) -> Result<Option<Picture>, MediaError> {
        if let Some(first) = self.first.take().filter(|f| f.at >= from) {
            self.given = Some(first.at);
            return Ok(Some(first));
        }
        if from > self.at() + FAR {
            self.start(from)?;
        }
        let from = from.min(self.given.map_or(from, |given| given + JERK));
        let (width, height) = self.size;
        let size = width as usize * height as usize * 3 / 2;
        loop {
            let at = self.at();
            let Some(program) = &mut self.running else {
                return Ok(None);
            };
            let Some(data) = read_picture(&mut program.says, size)? else {
                self.running = None;
                self.end = Some(at);
                return Ok(None);
            };
            self.count += 1;
            // The one on the screen at that moment is the last that comes before.
            if self.at() > from {
                self.given = Some(at);
                let yuv = Yuv::from_planes(width, height, data);
                return Ok(yuv.map(|yuv| Picture { at, yuv }));
            }
        }
    }

    fn seek(&mut self, to: Duration) -> Result<(), MediaError> {
        self.start(to)
    }

    fn end(&self) -> Duration {
        self.end.or(self.file.length).unwrap_or_default()
    }
}

/// The sound of a file that `ffmpeg` decompresses.
#[derive(Debug)]
pub struct OutsideMusic {
    file: Outside,
    leash: Leash,
    running: Option<Program>,
    /// Received already.
    first: Vec<f32>,
}

impl OutsideMusic {
    fn start(&mut self, from: Duration) -> Result<(), MediaError> {
        self.running = None;
        self.first.clear();
        let mut arguments = vec![OsString::from("-nostdin")];
        arguments.extend(beginning(&self.file.path, self.file.kind, from));
        let rate = SAMPLE_RATE.to_string();
        // Silence where there is nothing: what follows is on time.
        let on_time = "aresample=async=1000:first_pts=0";
        arguments.extend(["-map", "0:a:0", "-vn", "-sn", "-dn", "-af", on_time].map(Into::into));
        arguments.extend(["-ac", "2", "-ar", &rate, "-f", "f32le", "pipe:1"].map(Into::into));
        self.running = Some(Program::start("ffmpeg", &arguments, &self.leash)?);
        Ok(())
    }
}

impl Music for OutsideMusic {
    fn next(&mut self, out: &mut Vec<f32>) -> Result<bool, MediaError> {
        /// A twentieth of a second.
        const PIECE: u64 = SAMPLE_RATE as u64 / 20 * 8;
        if !self.first.is_empty() {
            out.append(&mut self.first);
            return Ok(true);
        }
        let Some(program) = &mut self.running else {
            return Ok(false);
        };
        let mut data = Vec::new();
        let mut piece = program.says.by_ref().take(PIECE);
        piece.read_to_end(&mut data)?;
        let samples = data.as_chunks::<8>().0.as_flattened().as_chunks::<4>().0;
        out.extend(samples.iter().map(|s| {
            let s = f32::from_le_bytes(*s);
            if s.is_finite() {
                s.clamp(-4.0, 4.0)
            } else {
                0.0
            }
        }));
        if samples.is_empty() {
            self.running = None;
        }
        Ok(!samples.is_empty())
    }

    fn seek(&mut self, to: Duration) -> Result<(), MediaError> {
        self.start(to)
    }

    fn length(&self) -> Option<Duration> {
        self.file.length
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_known_by_what_they_begin_with() {
        let mut stream = vec![0; 600];
        for i in 0..3 {
            stream[i * 188] = 0x47;
        }
        for (head, kind) in [
            (&b"\x00\x00\x00\x20ftypisom"[..], Some("mov")),
            (b"\x1A\x45\xDF\xA3\x01\x00", Some("matroska")),
            (b"RIFF\x00\x00\x00\x00AVI LIST", Some("avi")),
            (b"RIFF\x00\x00\x00\x00WAVEfmt ", Some("wav")),
            (b"\xFF\xFB\x90\x00", Some("mp3")),
            (b"\xFF\xF1\x50\x80", Some("aac")),
            (&stream, Some("mpegts")),
            // Lists of other files, whatever they are called.
            (b"#EXTM3U\n#EXTINF:1,\nhttp://example.org/", None),
            (b"ffconcat version 1.0\nfile '/etc/passwd'", None),
            (b"<?xml version='1.0'?><svg/>", None),
            (b"", None),
        ] {
            assert_eq!(kind_of(head), kind, "{head:?}");
        }
    }

    #[test]
    fn what_ffprobe_says_is_understood() {
        let said = r#"streams.stream.0.index=0
streams.stream.0.codec_type="video"
streams.stream.0.avg_frame_rate="0/0"
streams.stream.0.disposition.attached_pic=1
streams.stream.1.index=1
streams.stream.1.codec_type="video"
streams.stream.1.color_space="bt709"
streams.stream.1.avg_frame_rate="24000/1001"
streams.stream.1.disposition.attached_pic=0
streams.stream.2.index=2
streams.stream.2.codec_type="audio"
streams.stream.2.avg_frame_rate="0/0"
format.duration="8.021000"
format.tags.title="Dire \"non\"\nou \\ pas"
"#;
        let found = Outside::read(said);
        assert!(found.has_film && found.has_sound);
        assert_eq!(found.rate, (24000, 1001));
        assert_eq!(found.matrix, Some(Matrix::Bt709));
        assert_eq!(found.length, Some(Duration::from_millis(8021)));
        assert_eq!(found.tags.title.unwrap(), r#"Dire "non" ou \ pas"#);

        let song = Outside::read(&said[..said.find("streams.stream.1").unwrap()]);
        assert!(!song.has_film && !song.has_sound);
        let fast = said.replace("24000/1001", "90000/1");
        assert_eq!(Outside::read(&fast).rate, FASTEST);
        assert_eq!(Outside::read("n'importe quoi\n=\n").length, None);
    }

    #[test]
    fn pictures_are_cut_out_of_what_comes() {
        let mut stream = b"YUV4MPEG2 W4 H2 F30:1 Ip A1:1 C420jpeg XYSCSS=420JPEG\n".to_vec();
        for value in [1u8, 2] {
            stream.extend(b"FRAME\n");
            stream.extend([value; 12]);
        }
        stream.extend(b"FRAME\nabc");
        let mut from = &stream[..];
        assert_eq!(read_head(&mut from).unwrap(), (4, 2));
        assert_eq!(read_picture(&mut from, 12).unwrap(), Some(vec![1; 12]));
        assert_eq!(read_picture(&mut from, 12).unwrap(), Some(vec![2; 12]));
        assert_eq!(read_picture(&mut from, 12).unwrap(), None);
        for bad in [
            &b""[..],
            b"YUV4MPEG2 W0 H2\n",
            b"YUV4MPEG2 W99999 H2\n",
            b"GIF89a\n",
        ] {
            assert!(read_head(&mut { bad }).is_err());
        }
    }
}
