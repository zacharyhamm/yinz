//! Isolated historical transcript endpoint. Never selected by the shipping worker.
fn main() -> anyhow::Result<()> {
    yinz_steel::worker::run_history()
}
