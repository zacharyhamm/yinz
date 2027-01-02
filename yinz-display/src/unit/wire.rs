use super::*;
use smithay::reexports::rustix::net::{socketpair, AddressFamily, SocketFlags, SocketType};
use std::os::unix::fs::MetadataExt;

fn pair() -> (OwnedFd, OwnedFd) {
    socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap()
}

fn picture(width: usize, height: usize, pixel: u32) -> Picture {
    Picture::new(width, height, vec![pixel; width * height])
}

fn held([shift, ctrl, alt, logo]: [bool; 4]) -> Modifiers {
    Modifiers {
        shift,
        ctrl,
        alt,
        logo,
    }
}

#[test]
fn requests_arrive_as_they_were_sent() {
    let (window, app) = pair();
    let view = View {
        width: 1920,
        height: 70_000,
        focused: true,
    };
    for request in [
        Request::Show(view),
        Request::Show(View {
            focused: false,
            ..view
        }),
        Request::Hide,
        Request::Presented,
        Request::Take,
        Request::Opened,
        Request::Close,
        Request::Input(Input::Motion {
            x: -3.5,
            y: 70_000.25,
            modifiers: held([true, false, false, true]),
        }),
        Request::Input(Input::Button {
            button: 0x111,
            pressed: true,
            modifiers: held([false, true, false, false]),
        }),
        Request::Input(Input::Button {
            button: 0x111,
            pressed: false,
            modifiers: held([false; 4]),
        }),
        Request::Input(Input::Wheel {
            x: -1.0,
            y: 2.5,
            unit: Unit::Lines,
            ended: false,
            modifiers: held([true; 4]),
        }),
        Request::Input(Input::Wheel {
            x: 0.0,
            y: -7.75,
            unit: Unit::Pixels,
            ended: true,
            modifiers: held([false, false, true, false]),
        }),
        Request::Input(Input::Leave),
        Request::Key(BareKey::Char('a'), held([false; 4])),
        Request::Key(
            BareKey::Char('\u{10ffff}'),
            held([true, false, true, false]),
        ),
        Request::Key(BareKey::F(0), held([false; 4])),
        Request::Key(BareKey::F(255), held([false, true, false, true])),
    ]
    .into_iter()
    .chain(NAMED_KEYS.map(|key| Request::Key(key, held([false, true, false, false]))))
    {
        request.send(&window).unwrap();
        let packet = receive(&app).unwrap().unwrap();
        assert_eq!(Request::read(&packet).unwrap(), request);
    }
    assert_eq!(receive(&app).err(), Some(Errno::WOULDBLOCK));
    drop(window);
    assert!(receive(&app).unwrap().is_none());
}

#[test]
fn a_greeting_is_understood_by_every_version() {
    let (window, app) = pair();
    let later = Greeting {
        version: 7,
        takes_pointer: false,
        takes_keys: false,
    };
    greet(&app, later).unwrap();
    greet(&app, Greeting::OWN).unwrap();
    // An app from before the pointer, one from before the keys, and a later version that says
    // more.
    send(&app, b"yinz-app\x01\0\0\0", None).unwrap();
    send(&app, b"yinz-app\x01\0\0\0\x01\0\0\0", None).unwrap();
    send(&app, b"yinz-app\x08\0\0\0\x07\0\0\0and more", None).unwrap();
    send(&app, b"yinz-ap", None).unwrap();
    Request::Hide.send(&app).unwrap();
    let greetings: Vec<_> = (0..7)
        .map(|_| receive(&window).unwrap().unwrap().greeting())
        .collect();
    let greeting = |version, takes_pointer, takes_keys| {
        Some(Greeting {
            version,
            takes_pointer,
            takes_keys,
        })
    };
    assert_eq!(
        greetings,
        [
            greeting(7, false, false),
            greeting(VERSION, true, true),
            greeting(1, false, false),
            greeting(1, true, false),
            greeting(8, true, true),
            None,
            None
        ]
    );
}

/// Another window of Yinz could send anything.
#[test]
fn a_key_that_does_not_exist_is_an_error() {
    let (window, app) = pair();
    for number in [0xd800, FIRST_NAMED_KEY + 20 + 256, u32::MAX] {
        send(&window, &message(11, [number, 0, 0]), None).unwrap();
        let packet = receive(&app).unwrap().unwrap();
        assert!(Request::read(&packet).is_err(), "{number:x}");
    }
}

/// The start of a greeting is all that a window from before the pointer reads.
#[test]
fn a_greeting_starts_as_it_always_did() {
    let (window, app) = pair();
    greet(&app, Greeting::OWN).unwrap();
    let packet = receive(&window).unwrap().unwrap();
    assert!(packet.bytes.starts_with(b"yinz-app\x01\0\0\0"));
}

#[test]
fn cursors_arrive_as_they_were_sent() {
    let (window, app) = pair();
    let drawn = Cursor::Drawn {
        picture: picture(MAX_CURSOR_SIDE, 3, 0x8040_2010),
        hotspot: (MAX_CURSOR_SIDE - 1, 2),
    };
    let named = ICONS.into_iter().map(Cursor::Named);
    for cursor in named.chain([Cursor::Hidden, drawn]) {
        send_cursor(&app, &cursor).unwrap();
        let packet = receive(&window).unwrap().unwrap();
        assert_eq!(Update::read(packet).unwrap(), Update::Cursor(cursor));
    }

    // One that only a later version has a name for.
    send(&app, &message(4, [999, 0, 0]), None).unwrap();
    let packet = receive(&window).unwrap().unwrap();
    let arrow = Update::Cursor(Cursor::Named(CursorIcon::Default));
    assert_eq!(Update::read(packet).unwrap(), arrow);

    let sealed = memory(&[0; 4 * 600]).unwrap();
    for (numbers, error) in [
        ([2 | 3 << 16, 2, 0], "outside its picture"),
        ([2 | 3 << 16, 0, 3], "outside its picture"),
        ([600 | 1 << 16, 0, 0], "a picture of 600x1"),
        ([0, 0, 0], "a picture of 0x0"),
    ] {
        send(&app, &message(6, numbers), Some(&sealed)).unwrap();
        let packet = receive(&window).unwrap().unwrap();
        let refused = format!("{:#}", Update::read(packet).unwrap_err());
        assert!(refused.contains(error), "{refused}");
    }
}

/// Input stops long before the connection is full.
#[test]
fn a_connection_has_space_left_when_the_other_end_falls_behind() {
    let (window, app) = pair();
    let mut waiting = 0;
    while keeps_up(&window) {
        Request::Input(Input::Leave).send(&window).unwrap();
        waiting += 1;
    }
    for _ in 0..waiting {
        Request::Hide.send(&window).unwrap();
    }
    while let Ok(Some(_)) = receive(&app) {}
    assert!(keeps_up(&window));
    drop(app);
    assert!(keeps_up(&window), "sending finds out that nobody is there");
}

#[test]
fn what_no_version_sends_is_refused() {
    let (window, app) = pair();
    for bytes in [
        message(1, [0, 48, 0]).as_slice(),
        &message(1, [64, 0, 0]),
        &message(12, [1, 1, 1]),
        b"\x02",
    ] {
        send(&window, bytes, None).unwrap();
        let packet = receive(&app).unwrap().unwrap();
        assert!(Request::read(&packet).is_err(), "{bytes:?}");
    }
    send(&window, &[1; 65], None).unwrap();
    assert_eq!(receive(&app).err(), Some(Errno::MSGSIZE));
}

/// The inode of the memory that came with the next picture, and that picture.
fn next_picture(window: &OwnedFd) -> (u64, Update) {
    let packet = receive(window).unwrap().unwrap();
    let memory = File::from(packet.file.as_ref().unwrap().try_clone().unwrap());
    let inode = memory.metadata().unwrap().ino();
    (inode, Update::read(packet).unwrap())
}

#[test]
fn two_memories_take_turns_until_the_size_changes() {
    let (window, app) = pair();
    let mut outbox = Outbox::default();
    let mut inodes = Vec::new();
    for pixel in 1..=4 {
        let sent = picture(5, 3, pixel);
        outbox.send(&app, Some(&sent)).unwrap();
        let (inode, received) = next_picture(&window);
        assert_eq!(received, Update::Picture(sent));
        inodes.push(inode);
    }
    assert_ne!(inodes[0], inodes[1]);
    assert_eq!(inodes[..2], inodes[2..]);

    let smaller = picture(4, 3, 9);
    outbox.send(&app, Some(&smaller)).unwrap();
    let (inode, received) = next_picture(&window);
    assert_eq!(received, Update::Picture(smaller));
    assert!(!inodes.contains(&inode));

    outbox.send(&app, None).unwrap();
    let packet = receive(&window).unwrap().unwrap();
    assert_eq!(Update::read(packet).unwrap(), Update::NoPicture);
}

#[test]
fn a_picture_that_its_memory_cannot_hold_is_refused() {
    let (window, app) = pair();
    let refused = |size: [u32; 2], file: Option<&File>| {
        send(&app, &message(1, [size[0], size[1], 0]), file).unwrap();
        let packet = receive(&window).unwrap().unwrap();
        format!("{:#}", Update::read(packet).unwrap_err())
    };
    let sealed = memory(&[0; 4 * 6]).unwrap();
    assert!(refused([2, 3], None).contains("without its memory"));
    assert!(refused([7, 1], Some(&sealed)).contains("7x1 pixels in 24 bytes"));
    for size in [[0, 3], [2, 0], [8193, 1], [1, u32::MAX]] {
        assert!(refused(size, Some(&sealed)).contains("a picture of"));
    }
    // The app could cut it off while the window reads it.
    let open = memfd_create("test", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).unwrap();
    let open = File::from(open);
    open.write_all_at(&[0; 4 * 6], 0).unwrap();
    assert!(refused([2, 3], Some(&open)).contains("can become shorter"));
    // Not memory at all.
    let null = File::open("/dev/null").unwrap();
    assert!(refused([2, 3], Some(&null)).contains("seals"));
}

#[test]
fn a_process_hears_which_app_it_runs() {
    let (window, process) = pair();
    let record = Record {
        app: crate::AppId::random().unwrap(),
        program: "\u{1}".repeat(255),
        owner: crate::Owner {
            host: Some("h".repeat(255)),
            session: "\"".repeat(255),
        },
    };
    assign(&window, &record).unwrap();
    settled(&window).unwrap();
    assert_eq!(assignment(&process).unwrap(), record);
    let packet = receive(&process).unwrap().unwrap();
    assert_eq!(Update::read(packet).unwrap(), Update::Settled);
    assert!(assignment(&process).is_err(), "the window said nothing");
    drop(window);
    assert!(assignment(&process).is_err(), "the window is gone");

    let longer = Record {
        program: "p".repeat(LONGEST_RECORD),
        ..record
    };
    assert!(assign(&process, &longer).is_err());
}

/// The system reports unread packets of an end that is gone before what that end sent.
#[test]
fn an_end_that_left_early_is_still_heard() {
    let (window, app) = pair();
    settled(&app).unwrap();
    Request::Hide.send(&window).unwrap();
    Request::Close.send(&window).unwrap();
    drop(window);
    for request in [Request::Hide, Request::Close] {
        let packet = receive(&app).unwrap().expect("a request");
        assert_eq!(Request::read(&packet).unwrap(), request);
    }
    assert!(receive(&app).unwrap().is_none());
}
