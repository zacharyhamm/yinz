#![forbid(unsafe_code)]

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let check = match args.as_slice() {
        [] => false,
        [arg] if arg == "--check" => true,
        _ => anyhow::bail!("usage: plugin-schema [--check]"),
    };
    yinz_plugin_protocol::schema::generate(check)
}
