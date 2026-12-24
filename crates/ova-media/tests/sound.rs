//! The sound of the system, for real. Needs a sound server with a null sink
//! called `nul`, never the computer's own devices, hence ignored by default:
//! see docs/milestones/M12-media.md.
#![cfg(target_os = "linux")]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use ova_media::sound::{Sound, SystemSound};

#[test]
#[ignore = "needs PULSE_SERVER to lead to a server with a null sink called nul"]
fn what_is_played_is_heard_soon_after() {
    let server = std::env::var("PULSE_SERVER").expect("PULSE_SERVER");
    assert!(server.starts_with("unix:"), "{server}");
    let devices = SystemSound.devices().unwrap();
    assert!(devices.outputs.iter().any(|d| d.id == "nul"), "{devices:?}");
    // What the speakers play is not offered as a microphone.
    assert!(!devices.inputs.iter().any(|d| d.id == "nul.monitor"));

    let (tell, told) = mpsc::channel();
    let heard = Box::new(move |samples: &[f32]| {
        let loud = samples.iter().any(|s| s.abs() > 0.1);
        let _ = tell.send((Instant::now(), samples.len(), loud));
    });
    let microphone = SystemSound.listen("nul.monitor", heard).unwrap();

    let begun = Instant::now();
    let (played, when) = mpsc::channel();
    let mut turn = 0.0f32;
    let mut first = true;
    let fill = Box::new(move |samples: &mut [f32]| {
        let sing = begun.elapsed() > Duration::from_millis(700);
        if sing && std::mem::take(&mut first) {
            let _ = played.send(Instant::now());
        }
        for s in samples {
            turn += 440.0 * std::f32::consts::TAU / 48_000.0;
            *s = if sing { turn.sin() * 0.5 } else { 0.0 };
        }
    });
    let speakers = SystemSound.play("nul", 1, fill).unwrap();

    std::thread::sleep(Duration::from_millis(900));
    // Resizing the terminal, for one, sends a signal: any thread may get it.
    for thread in std::fs::read_dir("/proc/self/task").unwrap() {
        let id = thread.unwrap().file_name().into_string().unwrap();
        let args = ["-WINCH", &id];
        let _ = std::process::Command::new("kill").args(args).status();
    }
    std::thread::sleep(Duration::from_millis(900));
    assert!(!microphone.is_lost() && !speakers.is_lost());
    let blocks: Vec<_> = told.try_iter().collect();
    let sung = when.try_recv().expect("samples were asked for");
    let samples: usize = blocks.iter().map(|b| b.1).sum();
    assert!(
        (60_000..100_000).contains(&samples),
        "{samples} samples in 1.8 s"
    );
    let first = blocks.iter().find(|b| b.2).expect("the tone was heard");
    let late = first.0.duration_since(sung);
    assert!(late < Duration::from_millis(120), "{late:?} late");
    println!(
        "entendu {late:?} après avoir été joué, blocs de {}",
        blocks[0].1
    );

    // Closing really closes.
    drop((microphone, speakers));
    std::thread::sleep(Duration::from_millis(200));
    told.try_iter().for_each(drop);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(told.try_iter().count(), 0);

    assert!(SystemSound.listen("introuvable", Box::new(|_| {})).is_err());
}
