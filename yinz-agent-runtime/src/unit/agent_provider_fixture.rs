pub(crate) fn register_samplebot() {
    use yinz_types::agent::provider::{register, AgentProvider};
    let provider: AgentProvider = serde_json::from_value(serde_json::json!({
        "kind":"samplebot", "executable":"samplebot",
        "launch": {
            "model_args":["--model","{value}"],
            "prompt_args":["--prompt","{value}"],
            "resume_args":["--session","{value}"],
            "resume_last_args":["--continue"],
            "permissions":{"auto":["--auto"],"skip":["--auto"]}
        },
        "restart": {
            "values":["-m","--model"],
            "switches":["--auto"],
            "forbidden_commands":["run"],
            "remove_values":["--prompt","-s","--session"],
            "remove_switches":["-c","--continue","--fork"],
            "keep_positionals":true,"max_positionals":1
        }
    }))
    .unwrap();
    register(0, provider).unwrap();
}
