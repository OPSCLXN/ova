//! Running the application in a real terminal.
//!
//! One loop, on the main thread: it waits for something to happen — a key, news
//! from a task, the clock — lets [`App`] deal with it, and draws. Drawing waits
//! until the terminal has taken the previous frame, but nothing else does: what
//! happens meanwhile is dealt with, and only the latest state is drawn.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ova_media::sight::SystemSight;
use ova_media::sound::SystemSound;
use ova_net::update::Updates;
use ova_net::ServerAddr;
use ova_term::{Event, Surface, Terminal};
use tokio::sync::{mpsc, Notify};

use crate::app::{App, AppEvent, Effect, FilmPace, Renewal, Setup};
use crate::config::{Config, Paths, State};
use crate::desktop;

/// What the program was asked to do.
#[derive(Debug)]
pub struct Options {
    /// Where its files are.
    pub paths: Paths,
    /// The user's preferences.
    pub config: Config,
    /// What it remembers.
    pub state: State,
    /// Go to this server rather than the last one.
    pub address: Option<ServerAddr>,
}

/// Why the application ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ending {
    /// The user quit, or the system asked for it.
    Quit,
    /// To begin again with this program, just installed.
    Restart(PathBuf),
}

/// News dealt with before drawing again, at most: a flood of them must not keep
/// the screen from moving.
const AT_ONCE: usize = 256;

/// Take over the terminal until the user quits.
///
/// # Errors
/// If this is not a terminal, or it stops working. It is in French, for the
/// user.
pub async fn run(options: Options) -> Result<Ending, String> {
    let ready = Arc::new(Notify::new());
    let wake = ready.clone();
    let (mut terminal, mut input) =
        Terminal::enter(move || wake.notify_one()).map_err(|e| e.to_string())?;

    let (keys, mut inputs) = mpsc::channel::<Event>(256);
    std::thread::Builder::new()
        .name("clavier".into())
        .spawn(move || {
            while let Ok(Some(event)) = input.wait() {
                if keys.blocking_send(event).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| e.to_string())?;

    let (events, mut news) = mpsc::channel::<AppEvent>(1024);
    let mut app = App::new(Setup {
        paths: options.paths,
        config: options.config,
        state: options.state,
        sound: Arc::new(SystemSound),
        sight: Arc::new(SystemSight),
        renewal: std::env::current_exe().ok().map(|program| Renewal {
            updates: Arc::new(Updates::usual()),
            program,
            // Connecting comes first.
            after: Duration::from_secs(10),
        }),
        events,
    });
    app.set_terminal(terminal.pixels(), terminal.capabilities().video);
    app.start(options.address);

    let mut surface = Surface::new(terminal.size());
    let mut stop = std::pin::pin!(asked_to_stop());
    let mut dirty = true;
    let outcome = loop {
        let mut ending = None;
        for effect in app.take_effects() {
            match effect {
                Effect::Quit => ending = Some(Ending::Quit),
                Effect::Restart(program) => ending = Some(Ending::Restart(program)),
                Effect::Copy(text) => {
                    terminal.copy(&text);
                    desktop::copy(&text);
                }
                Effect::Bell => terminal.bell(),
                Effect::Notify(title, body) => terminal.notify(&title, &body),
                Effect::Title(title) => terminal.set_title(&title),
                Effect::Open(url) => desktop::open(&url),
                Effect::Images(tier) => {
                    terminal.set_images(tier);
                    app.set_terminal(terminal.pixels(), terminal.capabilities().video);
                }
            }
            dirty = true;
        }
        if let Some(ending) = ending {
            break Ok(ending);
        }
        let mut pause = terminal.film_wait();
        if dirty && terminal.is_ready() {
            app.pace_films(FilmPace {
                held: !pause.is_zero(),
                pixels: terminal.film_pixels(),
            });
            surface.resize(terminal.size());
            app.draw(&mut surface);
            if let Err(e) = terminal.present(&mut surface) {
                break Err(e.to_string());
            }
            dirty = false;
        }
        if pause.is_zero() {
            pause = Duration::MAX;
        }

        let tick = tokio::time::sleep(app.next_tick().min(pause));
        tokio::select! {
            biased;
            event = inputs.recv() => match event {
                Some(event) => on_input(&mut app, &mut terminal, event),
                // The terminal is gone.
                None => break Ok(Ending::Quit),
            },
            Some(event) = news.recv() => app.on_event(event),
            () = ready.notified() => continue,
            () = &mut stop => break Ok(Ending::Quit),
            () = tick => app.on_tick(),
        }
        dirty = true;
        // What came meanwhile shows at once rather than one frame each.
        for _ in 0..AT_ONCE {
            if let Ok(event) = inputs.try_recv() {
                on_input(&mut app, &mut terminal, event);
            } else if let Ok(event) = news.try_recv() {
                app.on_event(event);
            } else {
                break;
            }
        }
    };
    // Leave the screen at once: saying goodbye can take a moment.
    terminal.leave();
    app.finish().await;
    outcome
}

fn on_input(app: &mut App, terminal: &mut Terminal, event: Event) {
    if let Event::Resize(size) = event {
        terminal.resized(size);
        app.set_terminal(terminal.pixels(), terminal.capabilities().video);
    }
    app.on_input(event);
}

/// Ends when the system asks the program to stop.
#[cfg(unix)]
async fn asked_to_stop() {
    use tokio::signal::unix::{signal, SignalKind};
    let kinds = [
        SignalKind::terminate(),
        SignalKind::hangup(),
        SignalKind::interrupt(),
    ];
    let [Ok(mut a), Ok(mut b), Ok(mut c)] = kinds.map(signal) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = a.recv() => {}
        _ = b.recv() => {}
        _ = c.recv() => {}
    }
}

/// Ends when the system asks the program to stop.
#[cfg(windows)]
async fn asked_to_stop() {
    use tokio::signal::windows::{ctrl_close, ctrl_shutdown};
    let (Ok(mut a), Ok(mut b)) = (ctrl_close(), ctrl_shutdown()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = a.recv() => {}
        _ = b.recv() => {}
    }
}
