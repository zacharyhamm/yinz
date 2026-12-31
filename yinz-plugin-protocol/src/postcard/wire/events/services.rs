//! Revision 4 keeps the revision 3 families and binds each new command
//! to its own success tag, even where several commands return unit.
use super::*;
use crate::{LaunchReply, TypedReply};
use d::{CommandType, PluginCommand};
use yinz_types::{pick, project_config};

record!(CallV4 {
    exchange_id: u64, actor: Option<Option<Actor<'a>>>, permission_id: Option<&'a str>,
    command: RequestV4<'a>
});
variants!(RequestV4<'a> { Previous(RequestV3<'a>), Service(Box<ServiceCommand<'a>>) });
record!(ReplyV4 { exchange_id: u64, next_id: u64, reply: AnswerV4<'a> });
variants!(AnswerV4<'a> { Previous(AnswerV3<'a>), Service(Box<ServiceSuccess<'a>>) });

pub(in crate::postcard) const LOST_FIELDS: &str =
    "this Yinz version cannot receive newer agent provider fields; update Yinz or remove \
     model_env, effort_env, permission_env, slash_commands, reset_command, mid_turn and \
     clear_key_mid_turn";

type Buffer<'a> = Binary<'a, false>;
choices!(Verb => d::HttpVerb { Get, Post, Put, Delete, Patch });
view!(FileEntry<'a> => d::FsEntry { path: &'a str, metadata: Option<FileInfo> });
view!(Probe<'a> => d::PaneGitProbe {
    host: &'a str, cwd: &'a str, exit_code: Option<i32>, metadata: Buffer<'a>, config: Buffer<'a>
});
view!(Section<'a> => d::WebSection {
    id: &'a str, label: &'a str, module: &'a str, registration: &'a str
});
view!(CardField<'a> => d::WebAgentCardField { prefix: &'a str, field: &'a str });
view!(CardLink<'a> => d::WebAgentCardLink { page: &'a str, field: &'a str });
view!(CardAction<'a> => d::WebCardAction { id: &'a str, label: &'a str });
view!(EventAction<'a> => d::WebEventAction { id: &'a str, label: &'a str, assistant_reply: bool });
view!(Timeline<'a> => d::WebAgentTimeline {
    run_link: bool, event_field: Option<&'a str>, action: Option<EventAction<'a>>
});
view!(Card<'a> => d::WebAgentCard {
    id: &'a str, section: &'a str, key: &'a str, label: Vec<CardField<'a>>, badge: bool,
    link: Option<CardLink<'a>>, action: Option<CardAction<'a>>, inspector_label: Option<&'a str>,
    timeline: Option<Timeline<'a>>
});

choices!(PickKind => pick::PickKind { Directory, File });
view!(Options<'a> => pick::PickOptions {
    kind: PickKind, roots: Option<Vec<&'a str>>, extensions: Option<Vec<&'a str>>,
    hidden: Option<bool>, timeout_ms: Option<u64>
});
view!(PickRequest<'a> => pick::PickRequest { options: Options<'a>, cwd: &'a str });
variants!(Picker<'a> {
    Start((&'a str, Options<'a>)), Cancel((&'a str, bool)), Request(()),
    Attach(Pane), Complete(PickOutcome<'a>)
});
impl<'a> Project<'a, pick::PickCommand> for Picker<'a> {
    fn project(v: &'a pick::PickCommand) -> Result<Self> {
        use pick::PickCommand::*;
        Ok(match v {
            Start {
                request_id,
                options,
            } => Self::Start((request_id, Options::project(options)?)),
            Cancel {
                request_id,
                timeout,
            } => Self::Cancel((request_id, *timeout)),
            Request => Self::Request(()),
            Attach { pane_id } => Self::Attach(Pane::project(pane_id)?),
            Complete { result } => Self::Complete(PickOutcome::project(result)?),
        })
    }
    fn guest(self) -> Result<pick::PickCommand> {
        use pick::PickCommand::*;
        Ok(match self {
            Self::Start((id, options)) => Start {
                request_id: id.into(),
                options: options.guest()?,
            },
            Self::Cancel((id, timeout)) => Cancel {
                request_id: id.into(),
                timeout,
            },
            Self::Request(()) => Request,
            Self::Attach(pane) => Attach {
                pane_id: pane.guest()?,
            },
            Self::Complete(result) => Complete {
                result: result.guest()?,
            },
        })
    }
}

choices!(RestartSession => agent::control::AgentRestartSession { Resume, Fresh });
view!(SpawnSpec<'a> => agent::AgentSpawnSpec {
    bubblewrap: bool, kind: Option<&'a str>, command: Option<&'a str>, args: Vec<&'a str>,
    model: Option<&'a str>, effort: Option<&'a str>, prompt: Option<&'a str>,
    branch: Option<&'a str>, base: Option<&'a str>, worktree: Option<bool>,
    worktree_dir: Option<&'a str>, env: Strings<'a>, permission_mode: Option<&'a str>,
    resume: Option<&'a str>, hooks: Option<bool>, reuse: Option<bool>,
    reuse_prompt: Option<&'a str>, allow_outside_worktree: Option<bool>
});
view!(Resolved<'a> => d::ResolvedProject { identity: &'a str, name: &'a str, root: Option<&'a str> });
view!(Matched<'a> => crate::ValidatedProjectMatch {
    root: &'a str, provider_identity: &'a str, display_name: &'a str, branch: Option<&'a str>
});
view!(ProjectSettings<'a> => project_config::ProjectConfig {
    default_branch: Option<&'a str>, sections: Vec<(&'a str, Node<'a>)>
});
view!(ProjectSnapshot<'a> => project_config::Snapshot {
    root: &'a str, source: Option<&'a str>, config: ProjectSettings<'a>, error: Option<&'a str>
});

record!(Spawned { pane_id: u32, branch: Option<&'a str>, cwd: Option<&'a str> });
record!(Restarted { pane_id: u32, session_id: Option<&'a str>, command: Vec<&'a str> });
impl<'a> Project<'a, LaunchReply> for Spawned<'a> {
    fn project(v: &'a LaunchReply) -> Result<Self> {
        let LaunchReply::SpawnAgent {
            pane_id,
            branch,
            cwd,
        } = v
        else {
            anyhow::bail!("expected SpawnAgent success")
        };
        Ok(Self {
            pane_id: pane_id.get(),
            branch: branch.as_deref(),
            cwd: cwd.as_deref(),
        })
    }
    fn guest(self) -> Result<LaunchReply> {
        Ok(LaunchReply::SpawnAgent {
            pane_id: self.pane_id.guest()?,
            branch: self.branch.guest()?,
            cwd: self.cwd.guest()?,
        })
    }
}
impl<'a> Project<'a, LaunchReply> for Restarted<'a> {
    fn project(v: &'a LaunchReply) -> Result<Self> {
        let LaunchReply::RestartAgentPane {
            pane_id,
            session_id,
            command,
        } = v
        else {
            anyhow::bail!("expected RestartAgentPane success")
        };
        ensure!(
            !command.is_empty(),
            "restart command requires an executable"
        );
        Ok(Self {
            pane_id: pane_id.get(),
            session_id: session_id.as_deref(),
            command: Vec::project(command)?,
        })
    }
    fn guest(self) -> Result<LaunchReply> {
        ensure!(
            !self.command.is_empty(),
            "restart command requires an executable"
        );
        Ok(LaunchReply::RestartAgentPane {
            pane_id: self.pane_id.guest()?,
            session_id: self.session_id.guest()?,
            command: self.command.guest()?,
        })
    }
}

macro_rules! replies {
    ($($name:ident => $model:ident($ty:ty)),+) => {
        variants!(ServiceSuccess<'a> { $($name($ty)),+ });
        impl<'a> ServiceSuccess<'a> {
            pub(in crate::postcard) fn project(kind: CommandType, reply: &'a TypedReply) -> Result<Self> {
                if let TypedReply::ProjectConfig(s) = reply {
                    configuration::check_nodes(s.config.sections.values(), 0)?;
                }
                Ok(match (kind, reply) {
                    $((CommandType::$name, TypedReply::$model(v)) => Self::$name(<$ty>::project(v)?),)+
                    _ => anyhow::bail!("unexpected service success for {kind}"),
                })
            }
            pub(in crate::postcard) fn guest(self) -> Result<(CommandType, TypedReply)> {
                let (kind, reply) = match self {
                    $(Self::$name(v) => (CommandType::$name, TypedReply::$model(v.guest()?)),)+
                };
                ensure!(crate::reply_model(&kind) == reply.model(), "unexpected reply model for {kind}");
                crate::reply_validation::validate(&reply)?;
                if let TypedReply::Pick(Some(request)) = &reply {
                    request.options.validate_for_request_reply_read().map_err(anyhow::Error::msg)
                        .context("invalid picker reply")?;
                }
                Ok((kind, reply))
            }
            pub(in crate::postcard) fn raw(self) -> Result<serde_json::Value> {
                let (kind, reply) = self.guest()?;
                crate::encode_host_reply(&kind, reply)
            }
        }
    };
}

macro_rules! services {
    (units { $($unit:ident => $um:ident($ut:ty)),+ }
     tuples { $($tuple:ident $(<$tl:lifetime>)? { $($arg:ident: $at:ty),+ } => $tm:ident($tt:ty)),+ }
     named { $($named:ident $(<$nl:lifetime>)? { $($field:ident: $ft:ty),+ } => $nm:ident($nt:ty)),+ }) => {
        $(record!(@impl $tuple $(<$tl>)? { $($arg: $at),+ });)+
        $(record!(@impl $named $(<$nl>)? { $($field: $ft),+ });)+
        variants!(ServiceCommand<'a> {
            $($unit(()),)+ $($tuple($tuple $(<$tl>)?)),+,$($named($named $(<$nl>)?)),+
        });
        impl<'a> ServiceCommand<'a> {
            pub(in crate::postcard) fn supports(kind: CommandType) -> bool {
                matches!(kind, $(CommandType::$unit |)+ $(CommandType::$tuple |)+ $(CommandType::$named)|+)
            }
            pub(in crate::postcard) fn project(command: &'a PluginCommand) -> Result<Self> {
                use PluginCommand as C;
                check_filters(command)?;
                // This projection has no place for them. Never drop them silently.
                ensure!(!registers_new_fields(command), LOST_FIELDS);
                Ok(match command {
                    $(C::$unit => Self::$unit(()),)+
                    $(C::$tuple($($arg),+) => Self::$tuple($tuple { $($arg: <$at>::project($arg)?),+ }),)+
                    $(C::$named { $($field),+ } => Self::$named($named { $($field: <$ft>::project($field)?),+ }),)+
                    _ => anyhow::bail!("expected service command"),
                })
            }
            pub(in crate::postcard) fn guest(self) -> Result<PluginCommand> {
                use PluginCommand as C;
                let command = match self {
                    $(Self::$unit(()) => C::$unit,)+
                    $(Self::$tuple(v) => C::$tuple($(v.$arg.guest()?),+),)+
                    $(Self::$named(v) => C::$named { $($field: v.$field.guest()?),+ }),+
                };
                check_filters(&command)?;
                Ok(command)
            }
        }
        replies! { $($unit => $um($ut),)+ $($tuple => $tm($tt),)+ $($named => $nm($nt)),+ }
    }
}
services! {
    units {
        GetHttpSections => WebSections(Vec<Section<'a>>),
        WatchFilesystem => Unit(()),
        GetAgentProviders => AgentProviders(Vec<AgentProvider<'a>>),
        GetProjectProviders => ProjectProviders(Vec<ProjectProvider<'a>>)
    }
    tuples {
        SetTimeout { seconds: Finite } => Unit(()),
        ExecCmd<'a> { argv: Vec<&'a str> } => Unit(()),
        HttpAgentCard<'a> { card: Card<'a> } => Unit(()),
        RunCommand<'a> { argv: Vec<&'a str>, env: Strings<'a>, cwd: &'a str, context: Strings<'a>,
            max_bytes: Option<u64>, stream: Option<bool> } => Unit(()),
        WebRequest<'a> { url: &'a str, verb: Verb, headers: Strings<'a>, body: Buffer<'a>,
            context: Strings<'a>, stream_id: Option<&'a str>, proxy: Option<&'a str> } => Unit(()),
        CancelWebRequest<'a> { stream_id: &'a str } => Unit(()),
        ScanHostFolder<'a> { path: &'a str } => Unit(()),
        ChangeHostFolder<'a> { path: &'a str } => Unit(()),
        Pick<'a> { command: Picker<'a> } => Pick(Option<PickRequest<'a>>),
        SetTabProjects<'a> { projects: Vec<(u64, &'a str)> } => Unit(()),
        SetProjectContext<'a> { projects: Vec<&'a str>, panes: Vec<(Pane, &'a str)>, names: Strings<'a> } => Unit(()),
        RegisterAgentProvider<'a> { provider: AgentProvider<'a> } => AgentProviders(Vec<AgentProvider<'a>>),
        RegisterProjectProvider<'a> { provider: ProjectProvider<'a> } => ProjectProviders(Vec<ProjectProvider<'a>>),
        ValidateProjectMatch<'a> { request: Metadata<'a> } => ValidatedProjectMatch(Matched<'a>),
        PublishProjectLocations<'a> { locations: Metadata<'a> } => Unit(())
    }
    named {
        HttpRespond<'a> { request_id: u64, response: &'a str } => Unit(()),
        HttpAssets<'a> { prefix: &'a str, directory: &'a str } => Unit(()),
        HttpPublish<'a> { path: &'a str, content_type: &'a str, body: &'a str } => Unit(()),
        HttpSection<'a> { id: &'a str, label: &'a str, module: &'a str, directory: &'a str } => Unit(()),
        FsRead<'a> { path: &'a str, max_bytes: Option<u64>, offset: Option<u64> } => FsRead(Buffer<'a>),
        FsList<'a> { path: &'a str } => FsList(Vec<FileEntry<'a>>),
        FsMetadata<'a> { path: &'a str, follow_symlinks: bool } => FsMetadata(Option<FileInfo>),
        FsWrite<'a> { path: &'a str, contents: Buffer<'a>, append: bool, create_dirs: bool } => Boolean(bool),
        FsRemove<'a> { path: &'a str, recursive: bool } => Boolean(bool),
        FsCreateDir<'a> { path: &'a str, all: bool } => Boolean(bool),
        FsRename<'a> { from: &'a str, to: &'a str } => Boolean(bool),
        GetPaneGitProbe<'a> { pane_id: Pane, cwd: &'a str, refresh_token: Option<&'a str> } => GitProbe(Option<Probe<'a>>),
        AgentControl<'a> { id: &'a str, request: &'a str } => Unit(()),
        AgentView<'a> { id: &'a str, request: &'a str } => Unit(()),
        RestartAgentPane<'a> { pane_id: Pane, prompt: Option<&'a str>, session: RestartSession,
            context: Strings<'a> } => Launch(Restarted<'a>),
        SetPaneAgent<'a> { pane_id: Pane, agent: Option<Agent<'a>> } => Unit(()),
        SetPaneAgentActivity<'a> { pane_id: Pane, expected: Agent<'a>, state: AgentState } => Unit(()),
        SetPaneAgentRun<'a> { pane_id: Pane, run_id: Option<&'a str> } => Unit(()),
        ResolveProject<'a> { directory: &'a str } => ResolvedProject(Option<Resolved<'a>>),
        ProjectConfigRead<'a> { directory: &'a str } => ProjectConfig(ProjectSnapshot<'a>),
        ProjectConfigWrite<'a> { directory: &'a str, source: &'a str, expected: Option<&'a str> } => ProjectConfig(ProjectSnapshot<'a>),
        SpawnAgent<'a> { spec: SpawnSpec<'a>, source_directory: Option<&'a str>, cwd: Option<&'a str>,
            name: Option<&'a str>, context: Strings<'a>, start_suppressed: bool } => Launch(Spawned<'a>),
        DataDefineEntity<'a> { namespace: Option<&'a str>, def: Entity<'a>, allow_destructive: bool } => DataSchema(Schema<'a>),
        DataApply<'a> { namespace: Option<&'a str>, mutations: Vec<Mutation<'a>> } => DataApply(Applied),
        DataFetch<'a> { request: Fetch<'a> } => DataFetch(RowsV1<'a>),
        DataCount<'a> { request: Fetch<'a> } => Unsigned(u64),
        DataWatch<'a> { request: Fetch<'a>, mode: WatchMode } => DataWatch(Watch<'a>),
        DataUnwatch { watch_id: u64 } => Boolean(bool),
        DataCatalog<'a> { namespace: Option<&'a str> } => DataCatalog(Vec<CatalogEntry<'a>>)
    }
}
