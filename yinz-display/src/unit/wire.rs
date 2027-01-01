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
    ] {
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
    greet(&app, 7).unwrap();
    // A later version can say more.
    send(&app, b"yinz-app\x08\0\0\0and more", None).unwrap();
    send(&app, b"yinz-ap", None).unwrap();
    Request::Hide.send(&app).unwrap();
    let greetings: Vec<_> = (0..4)
        .map(|_| receive(&window).unwrap().unwrap().greeting())
        .collect();
    assert_eq!(greetings, [Some(7), Some(8), None, None]);
}

#[test]
fn what_no_version_sends_is_refused() {
    let (window, app) = pair();
    for bytes in [
        message(1, [0, 48, 0]).as_slice(),
        &message(1, [64, 0, 0]),
        &message(9, [1, 1, 1]),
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
