//! A rate-limited loopback path between two production QUIC endpoints.
use super::*;
use nix::{
    sys::time::TimeValLike,
    time::{clock_gettime, ClockId},
};
use tokio::net::UdpSocket;
use yinz_runtime::render_compression::{decode, encode};
use yinz_tunnel::{client, server, Identity, SERVER_NAME};
use yinz_types::{
    render_negotiation as caps,
    structured_render::{FrameBuilder, WireCell},
};

fn cpu_us() -> i64 {
    clock_gettime(ClockId::CLOCK_PROCESS_CPUTIME_ID)
        .unwrap()
        .num_microseconds()
}

async fn compare(enabled: bool) -> u64 {
    let local = "127.0.0.1:0".parse().unwrap();
    let viewer = Identity::generate().unwrap();
    let host = Identity::generate().unwrap();
    let fingerprint = host.fingerprint();
    let relay = server(local, host, viewer.fingerprint()).unwrap();
    let helper = client(local, viewer, fingerprint).unwrap();
    let path = UdpSocket::bind(local).await.unwrap();
    let address = path.local_addr().unwrap();
    let source = relay.local_addr().unwrap();
    let destination = helper.local_addr().unwrap();
    let link = async {
        let mut packet = vec![0; 65536];
        loop {
            let (len, from) = path.recv_from(&mut packet).await.unwrap();
            let to = if from == source {
                // Serialize each downstream packet at one microsecond per bit.
                let due = tokio::time::Instant::now() + Duration::from_micros(8 * len as u64);
                tokio::time::sleep_until(due).await;
                destination
            } else {
                source
            };
            path.send_to(&packet[..len], to).await.unwrap();
        }
    };
    let workload = async {
        let (viewer, host) = tokio::join!(helper.connect(address, SERVER_NAME).unwrap(), async {
            relay.accept().await.unwrap().await
        });
        let (viewer, host) = (viewer.unwrap(), host.unwrap());
        let mut offer = caps::Offer::reader(None);
        if enabled {
            offer.features |= caps::QUIC_ZSTD;
        }
        let agreement = offer.select(None).unwrap();
        assert!(offer.accepts(&agreement, None));
        let mut terminal = TerminalState::new(24, 80);
        terminal.negotiate(agreement.clone(), None);
        let (mut input, mut frames) = viewer.open_bi().await.unwrap();
        input.write_all(b"start").await.unwrap();
        let (mut output, mut keys) = host.accept_bi().await.unwrap();
        keys.read_exact(&mut [0; 5]).await.unwrap();
        let bytes = || host.stats().udp_tx.bytes + viewer.stats().udp_tx.bytes;
        let before = bytes();
        let cpu = cpu_us();
        let mut latency = Vec::new();
        for seq in 1..=12 {
            let start = Instant::now();
            input.write_all(&[b'a' + seq]).await.unwrap();
            let mut key = [0];
            keys.read_exact(&mut key).await.unwrap();
            let mut builder = FrameBuilder::new(80, 24, seq.into());
            let repaint = seq % 4 == 1;
            builder.set_full_repaint(repaint);
            for row in 0..if repaint { 24 } else { 1 } {
                let cells = std::array::from_fn::<_, 80, _>(|col| WireCell {
                    ch: u32::from(key[0] + ((col + usize::from(row)) % 12) as u8),
                    ..WireCell::BLANK
                });
                builder.push_row(row, 0, &cells);
            }
            let raw = builder.finish();
            let mut frame = raw.clone();
            if agreement.features & caps::QUIC_ZSTD != 0 {
                encode(&mut frame);
            }
            output
                .write_all(&(frame.len() as u32).to_le_bytes())
                .await
                .unwrap();
            output.write_all(&frame).await.unwrap();
            let mut size = [0; 4];
            frames.read_exact(&mut size).await.unwrap();
            let mut received = vec![0; u32::from_le_bytes(size) as usize];
            frames.read_exact(&mut received).await.unwrap();
            let decoded = decode(received, enabled).unwrap();
            assert_eq!(decoded, raw);
            assert_eq!(terminal.apply_frame(&decoded).unwrap().seq, u64::from(seq));
            latency.push(start.elapsed().as_micros());
        }
        let used = cpu_us() - cpu;
        let sent = bytes() - before;
        latency.sort_unstable();
        eprintln!("compression={enabled} UDP bytes={sent} process CPU us={used} input-to-apply us median={} max={}", (latency[5] + latency[6]) / 2, latency.last().unwrap());
        sent
    };
    tokio::select! {
        bytes = workload => bytes,
        () = link => unreachable!(),
        () = tokio::time::sleep(Duration::from_secs(30)) => panic!("QUIC workload stalled"),
    }
}

#[tokio::test]
#[ignore = "slow-link comparison, run alone for process CPU measurements"]
async fn quic_render_compression_slow_link() {
    let raw = compare(false).await;
    let compressed = compare(true).await;
    assert!(compressed < raw);
}
