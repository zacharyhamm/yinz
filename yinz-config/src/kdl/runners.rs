use super::*;
use crate::config::{PluginRunner, PluginRunners};
use crate::kdl_parsing_error;

fn invalid(node: &KdlNode, why: &str) -> ConfigError {
    kdl_parsing_error!(format!("plugin_runners: {why}"), node)
}

fn block(node: &KdlNode) -> Result<&[KdlNode], ConfigError> {
    if node.ty().is_some() || !node.entries().is_empty() {
        return Err(invalid(
            node,
            "expected an unannotated block without arguments",
        ));
    }
    node.children()
        .map(|doc| doc.nodes())
        .ok_or_else(|| invalid(node, "expected braces"))
}

fn strings(node: &KdlNode) -> Result<Vec<String>, ConfigError> {
    if node.ty().is_some() {
        return Err(invalid(node, "unexpected type annotation"));
    }
    node.entries()
        .iter()
        .map(|entry| {
            entry
                .value()
                .as_string()
                .filter(|v| entry.name().is_none() && entry.ty().is_none() && !v.contains('\0'))
                .map(str::to_owned)
                .ok_or_else(|| {
                    kdl_parsing_error!("expected a positional string without NUL".to_owned(), entry)
                })
        })
        .collect()
}

fn environment(node: &KdlNode) -> Result<BTreeMap<String, String>, ConfigError> {
    let mut env = BTreeMap::new();
    for (index, child) in node
        .children()
        .into_iter()
        .flat_map(|doc| doc.nodes())
        .enumerate()
    {
        if index != 0 || child.name().value() != "env" {
            return Err(invalid(child, "only one env block is allowed"));
        }
        for var in block(child)? {
            let key = var.name().value();
            if key.is_empty() || key.contains(['=', '\0']) || var.children().is_some() {
                return Err(invalid(var, "invalid environment variable"));
            }
            let [value]: [String; 1] = strings(var)?
                .try_into()
                .map_err(|_| invalid(var, "expected one environment value"))?;
            if env.insert(key.to_owned(), value).is_some() {
                return Err(invalid(var, "duplicate environment key"));
            }
        }
    }
    Ok(env)
}

pub(crate) fn parse(doc: &KdlDocument) -> Result<PluginRunners, ConfigError> {
    let mut runners = PluginRunners::new();
    let Some(root) = single_top_level_block(doc, "plugin_runners")? else {
        return Ok(runners);
    };
    for node in block(root)? {
        let name = node.name().value();
        if name == "steel" {
            return Err(invalid(
                node,
                "Steel is retired. Remove or rename the steel key in plugin_runners, then update affected plugin.kdl files to use exec or a configured v1 runner",
            ));
        }
        if name.is_empty() || name.contains('\0') || name == "exec" {
            return Err(invalid(node, "invalid or reserved runner name"));
        }
        let mut tokens = strings(node)?.into_iter();
        let program = tokens
            .next()
            .filter(|p| !matches!(p.as_str(), "" | "." | ".."))
            .ok_or_else(|| invalid(node, "expected an executable name or path"))?;
        let definition = PluginRunner {
            program,
            args: tokens.collect(),
            env: environment(node)?,
        };
        if runners.insert(name.to_owned(), definition).is_some() {
            return Err(invalid(node, "duplicate runner name"));
        }
    }
    Ok(runners)
}

pub(super) fn to_kdl(table: &PluginRunners) -> KdlNode {
    let mut root = KdlNode::new("plugin_runners");
    for (name, runner) in table {
        let mut node = KdlNode::new(name.clone());
        node.push(runner.program.clone());
        for arg in &runner.args {
            node.push(arg.clone());
        }
        if !runner.env.is_empty() {
            let mut env = KdlNode::new("env");
            for (key, value) in &runner.env {
                let mut entry = KdlNode::new(key.clone());
                entry.push(value.clone());
                env.ensure_children().nodes_mut().push(entry);
            }
            node.ensure_children().nodes_mut().push(env);
        }
        root.ensure_children().nodes_mut().push(node);
    }
    quote_strings(&mut root);
    root
}

// kdl v1 can emit bare keyword names and choose a raw string delimiter
// that occurs inside the decoded value. Use escaped strings for both.
pub(crate) fn quote_strings(root: &mut KdlNode) {
    fn quote(node: &mut KdlNode) {
        let repr = KdlValue::String(node.name().value().to_owned()).to_string();
        node.name_mut().set_repr(repr);
        for entry in node.entries_mut() {
            let value = entry.value_mut();
            if let KdlValue::RawString(raw) = value {
                *value = KdlValue::String(std::mem::take(raw));
            }
        }
    }
    if let Some(children) = root.children_mut() {
        for runner in children.nodes_mut() {
            quote(runner);
            if let Some(env) = runner
                .children_mut()
                .as_mut()
                .and_then(|d| d.get_mut("env"))
                && let Some(vars) = env.children_mut()
            {
                for var in vars.nodes_mut() {
                    quote(var);
                }
            }
        }
    }
}
