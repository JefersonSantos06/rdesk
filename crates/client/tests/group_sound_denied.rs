//! A computer that does not allow sound keeps it from the group too: the session is still
//! told the group's sound exists, but is offered none.

mod sound;

use std::time::Duration;

use rdesk_client::conn::{AudioEvent, Cmd, UiEvent};
use rdesk_common::config::{AllowConfig, HostConfig};
use rdesk_proto::Feature;
use sound::{group_session, start_host, wait_for};

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_does_not_allow_sound_keeps_it_from_the_group() {
    let host = start_host(|port| HostConfig {
        port,
        allow: AllowConfig { audio: false, ..Default::default() },
        ..Default::default()
    })
    .await;
    let (handle, rx, audio) = group_session(&host);
    let f = wait_for(&rx, Duration::from_secs(30), |e| match e {
        UiEvent::Extensions(f) => Some(f),
        _ => None,
    })
    .expect("no answer on the extensions stream");
    assert!(f.contains(&Feature::GroupSound) && !f.contains(&Feature::Audio), "{f:?}");
    handle.cmd.send(Cmd::Audio(true)).unwrap();
    assert!(!matches!(audio.recv_timeout(Duration::from_secs(2)), Ok(AudioEvent::Start { .. })));

    let _ = handle.cmd.send(Cmd::Quit);
    let _ = tokio::task::spawn_blocking(move || handle.thread.join()).await;
    host.handle.shutdown().await;
}
