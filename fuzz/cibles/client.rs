//! A server that says anything, in any order, to someone who presses any key: the client
//! goes on, and draws it all.
#![no_main]

use std::sync::Arc;

use libfuzzer_sys::fuzz_target;
use ova_client::app::{App, AppEvent, Setup};
use ova_client::remote::NetEvent;
use ova_client::{Config, Paths, State};
use ova_media::sight::{Film, Sight, Wish};
use ova_media::sound::{Devices, Heard, Sound, SoundStream, Wanted};
use ova_media::{Device, MediaError};
use ova_net::NetError;
use ova_proto::{ServerInfo, ServerMsg};
use ova_term::{CellMetrics, Event, ImageTier, Key, KeyCode, Modifiers, Pixels, Size, Surface};
use postcard::take_from_bytes;
use tokio::sync::mpsc;

/// A computer without a microphone nor a camera.
#[derive(Debug)]
struct Nothing;

fn missing<T>() -> Result<T, MediaError> {
    Err(MediaError::Device("rien ici".into()))
}

impl Sound for Nothing {
    fn devices(&self) -> Result<Devices, MediaError> {
        missing()
    }
    fn listen(&self, _: &str, _: Heard) -> Result<SoundStream, MediaError> {
        missing()
    }
    fn play(&self, _: &str, _: u8, _: Wanted) -> Result<SoundStream, MediaError> {
        missing()
    }
}

impl Sight for Nothing {
    fn cameras(&self) -> Result<Vec<Device>, MediaError> {
        missing()
    }
    fn screens(&self) -> Result<Vec<Device>, MediaError> {
        missing()
    }
    fn film_camera(&self, _: &str, _: Wish) -> Result<Box<dyn Film>, MediaError> {
        missing()
    }
    fn film_screen(&self, _: &str, _: Wish) -> Result<Box<dyn Film>, MediaError> {
        missing()
    }
}

const KEYS: [KeyCode; 24] = [
    KeyCode::Up,
    KeyCode::Down,
    KeyCode::Left,
    KeyCode::Right,
    KeyCode::Enter,
    KeyCode::Esc,
    KeyCode::Tab,
    KeyCode::Char(' '),
    KeyCode::Char('r'),
    KeyCode::Char('e'),
    KeyCode::Char('d'),
    KeyCode::Char('@'),
    KeyCode::Char('é'),
    KeyCode::Backspace,
    KeyCode::PageUp,
    KeyCode::PageDown,
    KeyCode::F(1),
    KeyCode::F(2),
    KeyCode::F(3),
    KeyCode::F(4),
    KeyCode::F(5),
    KeyCode::F(8),
    KeyCode::Char('k'),
    KeyCode::Char('n'),
];

fn say(app: &mut App, event: NetEvent) {
    app.on_event(AppEvent::Net(1, event));
}

async fn live(data: &[u8]) {
    let home = std::env::temp_dir().join(format!("ova-client-{}", std::process::id()));
    let (events, mut coming) = mpsc::channel(1024);
    let mut app = App::new(Setup {
        paths: Paths::within(&home),
        config: Config::default(),
        state: State::default(),
        sound: Arc::new(Nothing),
        sight: Arc::new(Nothing),
        renewal: None,
        events,
    });
    let metrics = CellMetrics { w: 8, h: 16 };
    app.set_terminal(
        Pixels {
            tier: ImageTier::HalfBlock,
            metrics,
            largest: None,
            smooth: true,
        },
        true,
    );
    let mut surface = Surface::new(Size::new(100, 30));
    // Nobody is there: what follows says what a server would have.
    app.start(format!("127.0.0.1:9#{}", "ab".repeat(32)).parse().ok());
    let info = ServerInfo {
        name: "Essai".into(),
        version: "1".into(),
        open_registration: true,
        email_verification: false,
        email_available: false,
        max_attachment_bytes: 1 << 20,
        max_stream_kbps: 6000,
    };
    let Ok((sync, mut rest)) = take_from_bytes::<ServerMsg>(data) else {
        return;
    };
    let sync = matches!(sync, ServerMsg::Synced { .. }).then(|| Box::new(sync));
    // What it said before this answer.
    let mut meanwhile = Vec::new();
    while let Some((250.., after)) = rest.split_first() {
        let Ok((msg, after)) = take_from_bytes(after) else {
            break;
        };
        meanwhile.push(msg);
        rest = after;
    }
    let arrival = NetEvent::Connected {
        info,
        sync,
        meanwhile,
    };
    say(&mut app, arrival);
    app.draw(&mut surface);
    for _ in 0..200 {
        let Some((what, after)) = rest.split_first() else {
            break;
        };
        rest = after;
        match what {
            0..=99 => match take_from_bytes::<ServerMsg>(rest) {
                Ok((msg, after)) => {
                    rest = after;
                    let event = match what {
                        0..=59 => NetEvent::Event(msg),
                        n => NetEvent::Reply {
                            id: u32::from(n - 59),
                            msg,
                        },
                    };
                    say(&mut app, event);
                }
                Err(_) => break,
            },
            100..=199 => {
                let code = KEYS[usize::from(what - 100) % KEYS.len()];
                let held = [Modifiers::NONE, Modifiers::CTRL, Modifiers::ALT, Modifiers::NONE];
                let mods = held[usize::from(what - 100) / KEYS.len() % 4];
                app.on_input(Event::Key(Key::new(code, mods)));
            }
            200..=229 => {
                let size = Size::new(u16::from(what - 199) * 5, u16::from(what - 199) * 2);
                surface.resize(size);
                app.on_input(Event::Resize(size));
            }
            230..=239 => app.on_input(Event::Paste("a\r\n**b** :coeur: @alice\u{202e}".into())),
            240..=244 => say(
                &mut app,
                NetEvent::Disconnected {
                    why: NetError::Timeout,
                    retry: None,
                },
            ),
            _ => {
                app.on_tick();
                tokio::task::yield_now().await;
                while let Ok(event) = coming.try_recv() {
                    app.on_event(event);
                }
            }
        }
        app.draw(&mut surface);
        let _ = app.take_effects();
    }
}

fuzz_target!(|data: &[u8]| {
    // A runtime of its own: what an attempt began ends with it.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(live(data));
    runtime.shutdown_background();
});
