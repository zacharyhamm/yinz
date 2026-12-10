use serde_json::Value;

enum Field {
    Key(&'static str),
    Index(&'static str),
}

impl Field {
    fn get_mut(self, value: &mut Value) -> Option<&mut Value> {
        match self {
            Self::Key(key) => value.get_mut(key),
            Self::Index(index) => value.get_mut(index.parse::<usize>().ok()?),
        }
    }

    fn matches(&self, segment: &str) -> bool {
        match self {
            Self::Key(key) | Self::Index(key) => segment == *key,
        }
    }
}

enum CommandSlot {
    Payload,
    Field(Field),
    RunAction(Field),
}

fn command_slot(tag: &str) -> Option<CommandSlot> {
    Some(match tag {
        "Write" => CommandSlot::Payload,
        "FsWrite" => CommandSlot::Field(Field::Key("contents")),
        "WriteToPaneId" => CommandSlot::Field(Field::Index("0")),
        "WebRequest" => CommandSlot::Field(Field::Index("3")),
        "RunAction" => CommandSlot::RunAction(Field::Index("0")),
        _ => return None,
    })
}

enum ActionSlot {
    Bytes(&'static str),
    Wrapper(&'static str),
}

fn action_slot(tag: &str) -> Option<ActionSlot> {
    Some(match tag {
        "Write" | "WriteToPaneId" => ActionSlot::Bytes("bytes"),
        "PaneNameInput" | "TabNameInput" | "SearchInput" => ActionSlot::Bytes("input"),
        "RenameTerminalPane" | "RenamePluginPane" | "RenameTab" | "RenamePaneByPaneId" => {
            ActionSlot::Bytes("name")
        },
        "SkipConfirm" => ActionSlot::Wrapper("action"),
        _ => return None,
    })
}

fn tagged_payload(value: &mut Value) -> Option<(&str, &mut Value)> {
    let object = value.as_object_mut()?;
    if object.len() != 1 {
        return None;
    }
    let (tag, payload) = object.iter_mut().next()?;
    Some((tag, payload))
}

pub(crate) fn command_field(value: &mut Value) -> Option<&mut Value> {
    let (tag, payload) = tagged_payload(value)?;
    match command_slot(tag)? {
        CommandSlot::Payload => Some(payload),
        CommandSlot::Field(field) => field.get_mut(payload),
        CommandSlot::RunAction(field) => action_field(field.get_mut(payload)?),
    }
}

fn action_field(mut value: &mut Value) -> Option<&mut Value> {
    loop {
        let (tag, payload) = tagged_payload(value)?;
        match action_slot(tag)? {
            ActionSlot::Bytes(key) => return payload.get_mut(key),
            ActionSlot::Wrapper(key) => value = payload.get_mut(key)?,
        }
    }
}

/// Whether a path in a bare command uses compact byte markers for binary output.
///
/// This describes wire positions. The command decoder validates the actual Value shape.
pub fn is_compact_command_byte_path(path: &[String]) -> bool {
    let Some((tag, rest)) = path.split_first() else {
        return false;
    };
    match (command_slot(tag), rest) {
        (Some(CommandSlot::Payload), []) => true,
        (Some(CommandSlot::Field(field)), [segment]) => field.matches(segment),
        (Some(CommandSlot::RunAction(field)), [segment, action @ ..]) if field.matches(segment) => {
            action_byte_path(action)
        },
        (None, _) => data_command_byte_path(path),
        _ => false,
    }
}

fn action_byte_path(mut path: &[String]) -> bool {
    while let [tag, field, rest @ ..] = path {
        match action_slot(tag) {
            Some(ActionSlot::Bytes(key)) => return field == key && rest.is_empty(),
            Some(ActionSlot::Wrapper(key)) if field == key => path = rest,
            _ => return false,
        }
    }
    false
}

fn index(value: &str) -> bool {
    value.parse::<usize>().is_ok()
}

fn comparison(tag: &str) -> bool {
    matches!(tag, "Eq" | "Ne" | "Gt" | "Gte" | "Lt" | "Lte")
}

fn filter_byte_path(path: &[String]) -> bool {
    match path {
        [operation, rest @ ..] if operation == "Not" => filter_byte_path(rest),
        [operation, item, rest @ ..]
            if (operation == "And" || operation == "Or") && index(item) =>
        {
            filter_byte_path(rest)
        },
        [operation, value, blob] if comparison(operation) => value == "1" && blob == "Blob",
        [operation, values, item, blob] if operation == "In" => {
            values == "1" && index(item) && blob == "Blob"
        },
        _ => false,
    }
}
fn data_command_byte_path(path: &[String]) -> bool {
    match path {
        [command, def, attrs, attr, default, blob] if command == "DataDefineEntity" => {
            def == "def"
                && attrs == "attrs"
                && index(attr)
                && default == "default"
                && blob == "Blob"
        },
        [command, request, filter, rest @ ..]
            if matches!(command.as_str(), "DataFetch" | "DataCount" | "DataWatch")
                && request == "request"
                && filter == "filter" =>
        {
            filter_byte_path(rest)
        },
        [command, mutations, mutation, kind, rest @ ..]
            if command == "DataApply" && mutations == "mutations" && index(mutation) =>
        {
            match rest {
                [values, item, value, blob]
                    if values == "values" && (kind == "Put" || kind == "Update") =>
                {
                    index(item) && value == "1" && blob == "Blob"
                },
                // Direct Update comparisons historically emit numeric arrays.
                [filter, operation, _, _]
                    if kind == "Update" && filter == "filter" && comparison(operation) =>
                {
                    false
                },
                [filter, rest @ ..]
                    if matches!(kind.as_str(), "Update" | "Delete" | "AssertRows")
                        && filter == "filter" =>
                {
                    filter_byte_path(rest)
                },
                _ => false,
            }
        },
        _ => false,
    }
}
