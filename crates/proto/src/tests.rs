use super::*;
use proptest::prelude::*;

fn arb_key() -> impl Strategy<Value = Key> {
    (0..Key::ALL.len()).prop_map(|i| Key::ALL[i])
}

fn arb_button() -> impl Strategy<Value = MouseButton> {
    prop_oneof![
        Just(MouseButton::Left),
        Just(MouseButton::Right),
        Just(MouseButton::Middle),
        Just(MouseButton::Back),
        Just(MouseButton::Forward),
    ]
}

fn arb_input() -> impl Strategy<Value = InputEvent> {
    prop_oneof![
        (any::<u16>(), any::<u16>()).prop_map(|(x, y)| InputEvent::MouseMove { x, y }),
        (arb_button(), any::<bool>()).prop_map(|(button, down)| InputEvent::MouseButton { button, down }),
        (-100f32..100f32, -100f32..100f32).prop_map(|(dx, dy)| InputEvent::Scroll { dx, dy }),
        (arb_key(), any::<bool>()).prop_map(|(key, down)| InputEvent::Key { key, down }),
        ".{0,64}".prop_map(|text| InputEvent::Text { text }),
        Just(InputEvent::ReleaseAll),
        (any::<i16>(), any::<i16>()).prop_map(|(dx, dy)| InputEvent::MouseMoveBy { dx, dy }),
    ]
}

fn arb_tile() -> impl Strategy<Value = Tile> {
    (
        any::<u32>(),
        any::<u32>(),
        1u16..=64,
        1u16..=64,
        prop_oneof![Just(TileEncoding::Solid), Just(TileEncoding::Zstd), Just(TileEncoding::Jpeg)],
        proptest::collection::vec(any::<u8>(), 0..2048),
    )
        .prop_map(|(x, y, w, h, enc, data)| Tile { x, y, w, h, enc, data })
}

fn arb_client_msg() -> impl Strategy<Value = ClientMsg> {
    prop_oneof![
        (any::<u16>(), ".{0,32}").prop_map(|(proto, client_name)| ClientMsg::Hello {
            proto,
            client_name,
            methods: vec![AuthMethod::Resume, AuthMethod::PublicKey, AuthMethod::Password],
        }),
        ".{0,200}".prop_map(|public_key| ClientMsg::PubkeyQuery { public_key }),
        proptest::collection::vec(any::<u8>(), 0..512).prop_map(|ke1| ClientMsg::PasswordStart { ke1 }),
        (any::<[u8; 16]>(), any::<[u8; 32]>()).prop_map(|(session_id, mac)| ClientMsg::Resume { session_id, mac }),
        any::<u64>().prop_map(|t_us| ClientMsg::Ping { t_us }),
        ".{0,1000}".prop_map(|text| ClientMsg::Clipboard { text }),
        (any::<u32>(), ".{0,100}").prop_map(|(req, path)| ClientMsg::ListDir { req, path }),
        Just(ClientMsg::Probe),
    ]
}

fn roundtrip<T>(msg: &T) -> T
where
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    let buf = encode(msg).unwrap();
    let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
    assert_eq!(len, buf.len() - 4);
    decode(&buf[4..]).unwrap()
}

proptest! {
    #[test]
    fn input_roundtrip(ev in arb_input()) {
        prop_assert_eq!(roundtrip(&ev), ev);
    }

    #[test]
    fn tile_roundtrip(t in arb_tile()) {
        prop_assert_eq!(roundtrip(&t), t);
    }

    #[test]
    fn client_msg_roundtrip(m in arb_client_msg()) {
        prop_assert_eq!(roundtrip(&m), m);
    }

    #[test]
    fn batched_stream_roundtrip(evs in proptest::collection::vec(arb_input(), 0..32)) {
        let mut buf = Vec::new();
        for ev in &evs {
            encode_into(ev, &mut buf).unwrap();
        }
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let out = rt.block_on(async {
            let mut r: &[u8] = &buf;
            let mut out = Vec::new();
            while let Some(ev) = read_msg::<_, InputEvent>(&mut r, codec::MAX_SMALL_MSG).await.unwrap() {
                out.push(ev);
            }
            out
        });
        prop_assert_eq!(out, evs);
    }
}

#[tokio::test]
async fn clean_eof_is_none() {
    let mut r: &[u8] = &[];
    let m: Option<InputEvent> = read_msg(&mut r, 1024).await.unwrap();
    assert!(m.is_none());
}

#[tokio::test]
async fn truncated_length_prefix() {
    let mut r: &[u8] = &[1, 0];
    let e = read_msg::<_, InputEvent>(&mut r, 1024).await.unwrap_err();
    assert!(matches!(e, CodecError::Truncated), "{e:?}");
}

#[tokio::test]
async fn truncated_payload() {
    let buf = encode(&InputEvent::Text { text: "hello world".into() }).unwrap();
    let mut r: &[u8] = &buf[..buf.len() - 3];
    let e = read_msg::<_, InputEvent>(&mut r, 1024).await.unwrap_err();
    assert!(matches!(e, CodecError::Truncated), "{e:?}");
}

#[tokio::test]
async fn oversized_rejected_before_allocation() {
    let mut buf = (u32::MAX).to_le_bytes().to_vec();
    buf.extend_from_slice(&[0; 16]);
    let mut r: &[u8] = &buf;
    let e = read_msg::<_, InputEvent>(&mut r, 1024).await.unwrap_err();
    assert!(matches!(e, CodecError::TooLarge { .. }), "{e:?}");
}

#[tokio::test]
async fn garbage_payload_is_decode_error() {
    let buf = [3u8, 0, 0, 0, 0xff, 0xff, 0xff];
    let mut r: &[u8] = &buf;
    let e = read_msg::<_, InputEvent>(&mut r, 1024).await.unwrap_err();
    assert!(matches!(e, CodecError::Decode(_)), "{e:?}");
}

/// Moving by an offset is a new event at the end: the ones before keep their numbers, and a
/// host from before it cannot read it (so it is sent only to hosts that list the feature).
#[test]
fn relative_moves_come_after_the_older_events() {
    for m in [InputEvent::MouseMoveBy { dx: -3, dy: 120 }, InputEvent::MouseMoveBy { dx: i16::MIN, dy: i16::MAX }] {
        assert_eq!(roundtrip(&m), m);
    }
    assert_eq!(&encode(&InputEvent::ReleaseAll).unwrap()[4..], &[5]);
    assert_eq!(encode(&InputEvent::MouseMoveBy { dx: 1, dy: 0 }).unwrap()[4], 6);
    #[derive(serde::Deserialize, Debug)]
    #[allow(dead_code)]
    enum OldInputEvent {
        MouseMove { x: u16, y: u16 },
        MouseButton { button: crate::MouseButton, down: bool },
        Scroll { dx: f32, dy: f32 },
        Key { key: Key, down: bool },
        Text { text: String },
        ReleaseAll,
    }
    let bytes = encode(&InputEvent::MouseMoveBy { dx: 5, dy: -5 }).unwrap();
    assert!(decode::<OldInputEvent>(&bytes[4..]).is_err());
    let ext = ExtHost::Hello { rev: EXT_REV, features: vec![Feature::RelativeMouse] };
    assert_eq!(roundtrip(&ext), ext);
    const { assert!(EXT_REV >= 7) };
}

#[test]
fn extensions_roundtrip() {
    for m in [
        ExtClient::Hello { rev: EXT_REV },
        ExtClient::MaxSize { width: 1280, height: 720 },
        ExtClient::Cursor { on: true },
        ExtClient::Locks { caps: true, num: Some(false) },
        ExtClient::Locks { caps: false, num: None },
        ExtClient::AllowAgents { on: true },
    ] {
        assert_eq!(roundtrip(&m), m);
    }
    for m in [
        ExtHost::Hello { rev: EXT_REV, features: vec![Feature::MaxSize, Feature::Cursor, Feature::LockKeys] },
        ExtHost::Cursor { x: 65535, y: 0, visible: true },
        ExtHost::Agents(Some(crate::Perms::TERMINAL)),
        ExtHost::Agents(None),
    ] {
        assert_eq!(roundtrip(&m), m);
    }
}

/// Older peers must keep decoding the stream tags they know: new variants only go at the end.
#[test]
fn stream_tags_keep_their_numbers() {
    let tags = [StreamOpen::Input, StreamOpen::Acks, StreamOpen::File, StreamOpen::Terminal, StreamOpen::Extensions];
    for (i, t) in tags.iter().enumerate() {
        assert_eq!(&encode(t).unwrap()[4..], &[i as u8], "{t:?}");
    }
    // What an older host sees: a tag it cannot decode (it drops that stream only).
    #[derive(serde::Deserialize, Debug)]
    #[allow(dead_code)]
    enum OldStreamOpen {
        Input,
        Acks,
        File,
        Terminal,
    }
    assert!(decode::<OldStreamOpen>(&encode(&StreamOpen::Extensions).unwrap()[4..]).is_err());
}

#[test]
fn key_names_unique() {
    let mut names: Vec<_> = Key::ALL.iter().map(|k| k.name()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), Key::ALL.len());
}

#[test]
fn approval_codes_are_short_and_stable() {
    assert_eq!(api::approval_code("3f2a91c0deadbeef"), "3F2A-91C0");
    assert_eq!(api::approval_code("ab"), "AB");
}

#[test]
fn enroll_replies_are_tagged() {
    let p = serde_json::to_value(api::EnrollReply::Pending { code: "3F2A-91C0".into() }).unwrap();
    assert_eq!(p, serde_json::json!({"status": "pending", "code": "3F2A-91C0"}));
    let r: api::EnrollReply = serde_json::from_value(serde_json::json!({"status": "rejected"})).unwrap();
    assert!(matches!(r, api::EnrollReply::Rejected));
}

#[test]
fn presence_proofs_round_trip_through_the_header() {
    let p = api::HereProof {
        scope: api::Here::Manage,
        user_id: 42,
        timestamp: 1_700_000_000,
        endpoint: [7; 32],
        signature: [0xab; 64],
    };
    let h = p.to_header();
    assert!(h.starts_with("manage.42.1700000000."), "{h}");
    assert_eq!(api::HereProof::parse(&h), Some(p.clone()));
    // Scope, user and time are all signed.
    let view = api::HereProof { scope: api::Here::View, ..p.clone() };
    assert_ne!(view.signed_message(), p.signed_message());
    assert_ne!(api::HereProof { user_id: 43, ..p.clone() }.signed_message(), p.signed_message());
    for bad in ["", "admin.42.1.00.00", "view.x.1.00.00", &format!("{h}.extra"), &h[..h.len() - 1]] {
        assert_eq!(api::HereProof::parse(bad), None, "{bad}");
    }
}

#[test]
fn group_messages_round_trip() {
    let m = ExtHost::EdgePush { side: Side::Right, x: 1919, y: 540 };
    assert_eq!(roundtrip(&m), m);
    let m = ExtHost::Screens { rects: vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }], exact: true };
    assert_eq!(roundtrip(&m), m);
    let m = ExtClient::EnterAt { x: 0, y: 300 };
    assert_eq!(roundtrip(&m), m);
}

/// Groups come after everything older: a feature, a host message and a client message from
/// before rev 11 keep their numbers.
#[test]
fn group_variants_come_after_the_older_ones() {
    let tag = |b: Vec<u8>| b[4];
    assert_eq!(tag(encode(&Feature::Group).unwrap()), tag(encode(&Feature::AllowAgents).unwrap()) + 1);
    assert_eq!(
        tag(encode(&ExtHost::Screens { rects: vec![], exact: false }).unwrap()),
        tag(encode(&ExtHost::Agents(None)).unwrap()) + 1
    );
    assert_eq!(
        tag(encode(&ExtClient::EnterAt { x: 0, y: 0 }).unwrap()),
        tag(encode(&ExtClient::AllowAgents { on: true }).unwrap()) + 1
    );
    assert_eq!(ALPN_GROUP, b"rdesk-group/1");
}

#[test]
fn group_mail_round_trips() {
    let plan = GroupPlan {
        id: 7,
        owner: Some(3),
        members: vec![
            GroupPlace { host: [1; 32], name: "Este Mac".into(), x: 0, y: 0, w: 1920, h: 1080 },
            GroupPlace { host: [2; 32], name: "Casa".into(), x: -1920, y: 120, w: 1920, h: 1080 },
        ],
    };
    for m in [
        GroupMsg::Start(plan),
        GroupMsg::Lead { id: 7, by: [2; 32] },
        GroupMsg::Stop { id: 7 },
        GroupMsg::Listen { id: 7, at: Some([2; 32]), seq: 9 },
        GroupMsg::Listen { id: 7, at: None, seq: u64::MAX },
    ] {
        let m = ExtClient::Group(m);
        assert_eq!(roundtrip(&m), m);
    }
}

/// Group mail comes after everything from rev 11.
#[test]
fn group_mail_comes_after_rev_11() {
    let tag = |b: Vec<u8>| b[4];
    assert_eq!(tag(encode(&Feature::GroupMail).unwrap()), tag(encode(&Feature::Group).unwrap()) + 1);
    assert_eq!(
        tag(encode(&ExtClient::Group(GroupMsg::Stop { id: 1 })).unwrap()),
        tag(encode(&ExtClient::EnterAt { x: 0, y: 0 }).unwrap()) + 1
    );
    // Group mail came in rev 12; later revisions only add.
    const { assert!(EXT_REV >= 12) };
}
