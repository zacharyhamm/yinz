use super::*;

/// The descriptor as the `url` crate's re-exported serializer spelled it.
fn url_descriptor(plugin: &GitPlugin) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("repo", &plugin.repo);
    query.append_pair("entrypoint", &plugin.entrypoint.to_string_lossy());
    if let Some(revision) = &plugin.revision {
        let (key, value) = revision.property();
        query.append_pair(key, value);
    }
    format!("git://plugin?{}", query.finish())
}

#[test]
fn descriptors_match_the_url_serializer() {
    let repos = [
        "/tmp/tools",
        "/tmp/tools with spaces",
        "https://example.com/p.git?x=1&y=2",
        "git@example.com:team/p.git",
        "/tmp/a=b&c%20d+e",
        "/tmp/日本 copy #?%23",
        "/tmp/ü/ñ*-._~!'()",
    ];
    let entrypoints = [
        "main.scm",
        "plugin.kdl",
        "a b&c=?%/plugin.kdl",
        "src/my panel.scm",
        "a&b=c%d+e.ss",
        "ünï/cødé.sld",
    ];
    let revisions = [
        None,
        Some(GitRevision::Branch("feature/a b&c".into())),
        Some(GitRevision::Tag("release/one=1%".into())),
        Some(GitRevision::Commit("abcdef0".into())),
    ];
    for repo in repos {
        for entrypoint in entrypoints {
            for revision in &revisions {
                let plugin = GitPlugin {
                    repo: repo.into(),
                    entrypoint: entrypoint.into(),
                    revision: revision.clone(),
                };
                assert_eq!(plugin.descriptor(), url_descriptor(&plugin), "{plugin:?}");
            }
        }
    }
}
