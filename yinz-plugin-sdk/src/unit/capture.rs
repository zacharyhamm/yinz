use super::*;
use crate::{
    lifecycle::{actor, render},
    testing::{parent, Harness},
    v1::{Value, PORTS},
    *,
};

struct Output(&'static [u8]);
impl Plugin for Output {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn render(&mut self, _: usize, _: usize, h: &mut Host<'_>) -> String {
        h.log("ok");
        h.output().write_all(self.0).unwrap();
        "\0".repeat(200)
    }
}
#[test]
fn sdk_capture_limits() {
    assert_eq!(
        (PORTS.display, PORTS.log, PORTS.frame),
        (16 << 20, 4 << 20, 96 << 20)
    );
    let mut display = Buffer::new(3);
    for chunk in [&[0xe2][..], &[0x82, 0xac], &[]] {
        display.write_all(chunk).unwrap()
    }
    assert_eq!(display.remaining, 0);
    let mut p = Port::default();
    assert!(display.publish(&mut p));
    assert_eq!(p, Port::Text("€".into()));
    let mut excess = Buffer::new(1);
    for _ in 0..100 {
        excess.append(&[0; 32])
    }
    assert!(excess.bytes.is_empty() && excess.overflow);
    assert_eq!(excess.remaining, 0);
    for (bytes, expected) in [(b"ok".as_slice(), "ok"), (&[0xff], ""), (&[0; 128], "")] {
        let mut t = Harness::start(Output(bytes), parent()).unwrap();
        t.driver.wire.limits.frame = 350;
        let f = t.call(Some(actor(1)), render()).unwrap();
        assert!(f.value.is_err() && !f.loaded && !f.render_requested);
        assert_eq!(f.output, Port::Text(expected.into()));
        assert_eq!(f.diagnostics, Port::Text("ok\n".into()));
        assert_ne!(
            t.call(Some(actor(1)), v1::Operation::Unload).unwrap().value,
            Ok(Value::Unit)
        );
        assert_eq!(t.terminals().len(), 3);
    }
}

#[test]
fn oversized_panic_diagnostic_still_finishes() {
    struct Panics;
    impl Plugin for Panics {
        fn unload(&mut self, h: &mut Host<'_>) {
            h.log("retained");
            panic!("{}", "x".repeat(2000));
        }
    }
    let mut t = Harness::start(Panics, parent()).unwrap();
    t.driver.wire.limits.frame = 350;
    let f = t.call(Some(actor(1)), v1::Operation::Unload).unwrap();
    assert_eq!(f.value, Err("result exceeds frame limit".into()));
    assert_eq!(f.diagnostics, Port::Text("retained\n".into()));
    assert_eq!(t.terminals().len(), 2);
}
