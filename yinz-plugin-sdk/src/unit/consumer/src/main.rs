use yinz_plugin_sdk::{Capabilities, Host, Plugin, run};

struct Hello;

impl Plugin for Hello {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn render(&mut self, _: usize, _: usize, host: &mut Host<'_>) -> String {
        format!("Hello, client {}", host.actor().id)
    }
}

fn main() -> Result<(), yinz_plugin_sdk::Error> {
    run(Hello)
}
