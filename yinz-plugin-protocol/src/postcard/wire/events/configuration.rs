//! Callback revision 3. The command tag determines the success type.
//! Other command families retain the revision 2 request and response.
use super::*;
use crate::{reply_model, TypedReply};
use yinz_types::{
    configuration as cfg,
    data::{CommandType, PluginCommand},
};

impl SequenceItem for Metadata<'_> {
    const MIN_SIZE: usize = 2;
}
view!(Node<'a> => cfg::Node {
    name: &'a str, arguments: Vec<Metadata<'a>>, properties: Annotations<'a>, children: Vec<NodeChild<'a>>
});
recursive_child!(NodeChild, Node, cfg::Node);
view!(Patch<'a> => cfg::Patch { reset: bool, path: Vec<&'a str>, node: Option<Node<'a>> });
choices!(SaveTo => cfg::Destination { Session, Permanent });
view!(ConfigEdit<'a> => cfg::Edit {
    revision: &'a str, destination: SaveTo, patches: Vec<Patch<'a>>, reset: Vec<Vec<&'a str>>, preview: bool
});

view!(ExpectedKeys<'a> => d::ExpectedBindings {
    session_name: Option<&'a str>, mode: Mode, base_mode: Option<Mode>, kitty_keyboard: Option<bool>,
    keybinds: BindingsV1<'a>
});
view!(LayerKey<'a> => d::LayerBinding { keys: Vec<Key>, actions: Vec<ActionV1<'a>> });
view!(Layer<'a> => d::InputLayer { bindings: Vec<LayerKey<'a>>, swallow_unmatched: bool });
view!(ExecutableItem<'a> => d::ContextMenuItem {
    id: Option<u64>, label: &'a str, shortcut: Option<&'a str>, actions: Vec<ActionV1<'a>>,
    context: Strings<'a>, disabled: bool, separator: bool, published: Option<&'a str>
});
record!(Rebound { mode: Mode, key: Key, actions: Vec<ActionV1<'a>> });
impl SequenceItem for Rebound<'_> {
    const MIN_SIZE: usize = 4;
}
type Binding = (
    d::InputMode,
    keys::KeyWithModifier,
    Vec<yinz_types::input::actions::Action>,
);
impl<'a> Project<'a, Binding> for Rebound<'a> {
    fn project(v: &'a Binding) -> Result<Self> {
        Ok(Self {
            mode: Mode::project(&v.0)?,
            key: Key::project(&v.1)?,
            actions: Vec::project(&v.2)?,
        })
    }
    fn guest(self) -> Result<Binding> {
        Ok((self.mode.guest()?, self.key.guest()?, self.actions.guest()?))
    }
}

record!(OtherRequest { model: Model, command: Json<'a> });
record!(CallV3 {
    exchange_id: u64, actor: Option<Option<Actor<'a>>>, permission_id: Option<&'a str>,
    command: RequestV3<'a>
});
variants!(RequestV3<'a> { Other(OtherRequest<'a>), Configuration(Box<ConfigCommand<'a>>) });
record!(ReplyV3 { exchange_id: u64, next_id: u64, reply: AnswerV3<'a> });
variants!(AnswerV3<'a> { Other(Answer<'a>), Configuration(Box<ConfigSuccess<'a>>) });

macro_rules! commands {
    (units { $($unit:ident),+ }
     tuples { $($tuple:ident { $($arg:ident: $at:ty),+ }),+ }
     named { $($named:ident $(<$nl:lifetime>)? { $($field:ident: $ft:ty),+ }),+ }) => {
        $(record!($tuple { $($arg: $at),+ });)+
        $(record!(@impl $named $(<$nl>)? { $($field: $ft),+ });)+
        variants!(ConfigCommand<'a> {
            $($unit(()),)+ $($tuple($tuple<'a>),)+ $($named($named $(<$nl>)?)),+
        });
        impl<'a> ConfigCommand<'a> {
            pub(in crate::postcard) fn supports(kind: CommandType) -> bool {
                matches!(kind, $(CommandType::$unit |)+ $(CommandType::$tuple |)+ $(CommandType::$named)|+)
            }
            pub(in crate::postcard) fn project(command: &'a PluginCommand) -> Result<Self> {
                use PluginCommand as C;
                crate::validate_command_native_metadata(command)?;
                if let C::EditConfiguration(edit) = command {
                    check_nodes(edit.patches.iter().filter_map(|p|p.node.as_ref()),0)?;
                }
                Ok(match command {
                    $(C::$unit => Self::$unit(()),)+
                    $(C::$tuple($($arg),+) => Self::$tuple($tuple { $($arg: <$at>::project($arg)?),+ }),)+
                    $(C::$named { $($field),+ } => Self::$named($named { $($field: <$ft>::project($field)?),+ }),)+
                    _ => anyhow::bail!("expected configuration command"),
                })
            }
            pub(in crate::postcard) fn guest(self) -> Result<PluginCommand> {
                use PluginCommand as C;
                Ok(match self {
                    $(Self::$unit(()) => C::$unit,)+
                    $(Self::$tuple(v) => C::$tuple($(v.$arg.guest()?),+),)+
                    $(Self::$named(v) => C::$named { $($field: v.$field.guest()?),+ }),+
                })
            }
        }
    };
}
commands! {
    units { GenerateRandomName, GetLayoutDir, GetConfigurationRevision }
    tuples {
        InspectConfiguration { theme: Option<&'a str> },
        EditConfiguration { edit: ConfigEdit<'a> },
        NewTabsWithLayout { kdl: &'a str },
        NewTabsWithLayoutInfo { layout: Layout<'a> },
        Reconfigure { config: &'a str, write: bool },
        RegisterDefaultKeybindings { kdl: &'a str },
        RunAction { action: ActionV1<'a>, context: Strings<'a> },
        OverrideLayout { layout: Layout<'a>, terminals: bool, plugins: bool, active: bool, context: Strings<'a> },
        DumpLayout { name: &'a str },
        ParseLayout { kdl: &'a str }
    }
    named {
        DumpSessionLayout { tab_index: Option<u64> },
        RebindKeys<'a> { keys_to_rebind: Vec<Rebound<'a>>, keys_to_unbind: Vec<(Mode, Key)>, write_config_to_disk: bool },
        RebindKeysGuarded<'a> { keys_to_rebind: Vec<Rebound<'a>>, keys_to_unbind: Vec<(Mode, Key)>, write_config_to_disk: bool, expected: Box<ExpectedKeys<'a>> },
        SetInputLayer<'a> { layer: Option<Layer<'a>> },
        SaveLayout<'a> { layout_name: &'a str, layout_kdl: &'a str, overwrite: bool },
        DeleteLayout<'a> { layout_name: &'a str },
        RenameLayout<'a> { old_layout_name: &'a str, new_layout_name: &'a str },
        EditLayout<'a> { layout_name: &'a str, context: Strings<'a> },
        SetContextMenu<'a> { request_id: u64, items: Vec<ExecutableItem<'a>> }
    }
}

// Keep the historical tuple descriptor. Individual successes additionally
// identify the meaning and order of its two otherwise identical fields.
pub(in crate::postcard) const RANGE_ADAPTER: &str =
    "catalog.range:[lower:finite-f64-bits,upper:finite-f64-bits]";

impl Project<'_, [f64; 2]> for (u64, u64) {
    fn project(v: &[f64; 2]) -> Result<Self> {
        ensure!(v.iter().all(|n| n.is_finite()), "nonfinite setting range");
        Ok((v[0].to_bits(), v[1].to_bits()))
    }
    fn guest(self) -> Result<[f64; 2]> {
        let v = [f64::from_bits(self.0), f64::from_bits(self.1)];
        ensure!(v.iter().all(|n| n.is_finite()), "nonfinite setting range");
        Ok(v)
    }
}
impl Project<'_, cfg::ActionPropertyValue> for Metadata<'_> {
    fn project(v: &cfg::ActionPropertyValue) -> Result<Self> {
        Ok(Self(crate::postcard::lifecycle::opaque(v)?.into()))
    }
    fn guest(self) -> Result<cfg::ActionPropertyValue> {
        serde_json::from_str(&self.0).context("decode configuration property")
    }
}
view!(Setting<'a> => cfg::ConfigurationSetting {
    name: &'a str, label: &'a str, kind: &'a str, choices: Vec<&'a str>, minimum: Option<u64>,
    maximum: Option<u64>, help: &'a str, timing: &'a str, path: Vec<&'a str>, default: &'a str,
    category: &'a str, range: Option<(u64,u64)>
});
type Nodes<'a> = Vec<(&'a str, Vec<Node<'a>>)>;
view!(Snapshot<'a> => cfg::ConfigurationSnapshot {
    revision: &'a str, catalog: Vec<Setting<'a>>, saved: Vec<Node<'a>>, clients: Nodes<'a>,
    overrides: Vec<Patch<'a>>, notice: &'a str, actions: Vec<Node<'a>>,
    action_properties: Vec<(&'a str, Annotations<'a>)>, action_children: Nodes<'a>,
    sections: Vec<&'a str>, section_timing: Strings<'a>, templates: Nodes<'a>, managed: Vec<Vec<&'a str>>
});
view!(Dump<'a> => crate::DumpSessionLayout { layout: &'a str, metadata: Option<LayoutDetails<'a>> });
variants!(Rebind<'a> {
    Conflict(&'a str), Applied(()), Saved(()), AppliedNotSaved((Option<&'a str>, &'a str))
});
impl<'a> Project<'a, d::RebindOutcome> for Rebind<'a> {
    fn project(v: &'a d::RebindOutcome) -> Result<Self> {
        use d::RebindOutcome::*;
        Ok(match v {
            Conflict { reason } => Self::Conflict(reason),
            Applied => Self::Applied(()),
            Saved => Self::Saved(()),
            AppliedNotSaved { file_path, reason } => {
                Self::AppliedNotSaved((Option::project(file_path)?, reason))
            },
        })
    }
    fn guest(self) -> Result<d::RebindOutcome> {
        use d::RebindOutcome::*;
        Ok(match self {
            Self::Conflict(reason) => Conflict {
                reason: reason.into(),
            },
            Self::Applied(()) => Applied,
            Self::Saved(()) => Saved,
            Self::AppliedNotSaved((path, reason)) => AppliedNotSaved {
                file_path: path.guest()?,
                reason: reason.into(),
            },
        })
    }
}
impl Project<'_, ()> for () {
    fn project(_: &()) -> Result<Self> {
        Ok(())
    }
    fn guest(self) -> Result<()> {
        Ok(())
    }
}
macro_rules! successes {
    ($($name:ident($ty:ty)),+) => {
        variants!(ConfigSuccess<'a> { $($name($ty)),+ });
        impl<'a> ConfigSuccess<'a> {
            pub(in crate::postcard) fn name(kind: CommandType) -> &'static str {
                match reply_model(&kind) {
                    $(crate::ReplyModel::$name => stringify!($name),)+
                    _ => panic!("unregistered configuration success for {kind}"),
                }
            }
            pub(in crate::postcard) fn project(reply: &'a TypedReply) -> Result<Self> {
                if let TypedReply::Configuration(s) = reply {
                    let nodes = s.saved.iter().chain(&s.actions)
                        .chain(s.overrides.iter().filter_map(|p|p.node.as_ref()))
                        .chain(s.clients.values().chain(s.templates.values()).chain(s.action_children.values()).flatten());
                    check_nodes(nodes,0)?;
                }
                Ok(match reply {
                    $(TypedReply::$name(v) => Self::$name(<$ty>::project(v)?),)+
                    _ => anyhow::bail!("expected configuration success"),
                })
            }
            pub(in crate::postcard) fn guest(self) -> Result<TypedReply> {
                Ok(match self { $(Self::$name(v) => TypedReply::$name(v.guest()?),)+ })
            }
            pub(in crate::postcard) fn checked(self, kind: CommandType) -> Result<TypedReply> {
                let reply = self.guest()?;
                ensure!(reply_model(&kind) == reply.model(), "mismatched HostReply model");
                crate::reply_validation::validate(&reply)?;
                Ok(reply)
            }
            pub(in crate::postcard) fn raw(self) -> Result<serde_json::Value> {
                match self.guest()? {
                    $(TypedReply::$name(v) => serde_json::to_value(v).context("project raw reply"),)+
                    _ => unreachable!(),
                }
            }
        }
    };
}
successes!(
    Unit(()),
    Boolean(bool),
    String(&'a str),
    TabIds(Vec<u64>),
    LayoutMetadata(LayoutDetails<'a>),
    DumpSessionLayout(Dump<'a>),
    Configuration(Snapshot<'a>),
    Rebind(Rebind<'a>)
);

// Bound the producer before the recursive projection builds any child lists.
pub(super) fn check_nodes<'a>(
    nodes: impl Iterator<Item = &'a cfg::Node>,
    depth: usize,
) -> Result<()> {
    for node in nodes {
        ensure!(depth < MAX_DEPTH, "configuration nesting limit");
        check_nodes(node.children.iter(), depth + 1)?;
    }
    Ok(())
}
