//! A keyboard-and-mouse group session hears the computer: the host offers it the sound, sends
//! it, says in its status who hears it, and says why when it has none to send.

mod sound;

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use rdesk_client::conn::{AudioEvent, Cmd, UiEvent};
use rdesk_common::config::HostConfig;
use rdesk_proto::Feature;
use sound::{group_session, recv_until, start_host, until, wait_for};

static AVAILABLE: AtomicBool = AtomicBool::new(true);

/// One 20 ms Opus packet of silence every 20 ms, for as long as the receiver lives.
fn start_source() -> anyhow::Result<tokio::sync::mpsc::Receiver<Vec<u8>>> {
    let (tx, rx) = tokio::sync::mpsc::channel(10);
    std::thread::spawn(move || {
        let mut enc = opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::Audio).unwrap();
        let silence = vec![0f32; 960 * 2];
        let mut out = vec![0u8; 4000];
        loop {
            let n = enc.encode_float(&silence, &mut out).unwrap();
            if tx.blocking_send(out[..n].to_vec()).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    Ok(rx)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_session_hears_the_computer() {
    let secs = Duration::from_secs;
    rdesk_host::audio::set_source(rdesk_host::audio::Source {
        available: || AVAILABLE.load(SeqCst),
        start: start_source,
    });
    let host = start_host(|port| HostConfig { port, ..Default::default() }).await;
    let (handle, rx, audio) = group_session(&host);

    // the_group_session_is_offered_the_sound
    let f = wait_for(&rx, secs(30), |e| match e {
        UiEvent::Extensions(f) => Some(f),
        _ => None,
    })
    .expect("no answer on the extensions stream");
    assert!(f.contains(&Feature::GroupSound) && f.contains(&Feature::Audio), "{f:?}");

    // it_hears_the_computer
    handle.cmd.send(Cmd::Audio(true)).unwrap();
    assert!(matches!(audio.recv_timeout(secs(5)), Ok(AudioEvent::Start { sample_rate: 48_000, channels: 2 })));
    assert!(matches!(audio.recv_timeout(secs(2)), Ok(AudioEvent::Packet(_))));

    // the_computer_says_who_hears_it
    assert!(until(secs(5), || host.handle.status().group.iter().any(|s| s.sound)).await);

    // turned off: no longer hearing
    handle.cmd.send(Cmd::Audio(false)).unwrap();
    assert!(until(secs(5), || host.handle.status().group.iter().all(|s| !s.sound)).await);

    // a_computer_with_no_sound_says_why
    AVAILABLE.store(false, SeqCst);
    handle.cmd.send(Cmd::Audio(true)).unwrap();
    let why = recv_until(&audio, secs(5), |e| match e {
        AudioEvent::Error(w) => Some(w),
        _ => None,
    })
    .expect("no reason");
    assert!(!why.is_empty());

    let _ = handle.cmd.send(Cmd::Quit);
    let _ = tokio::task::spawn_blocking(move || handle.thread.join()).await;
    host.handle.shutdown().await;
}
