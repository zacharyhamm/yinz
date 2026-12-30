//! Nested palette records in CommandPalette. Keep provider handles and user
//! values as literal strings, including text that looks like JSON.
use super::*;

view!(Scope<'a> => palette::Scope {
    registration: &'a str, opening: u64, view: u64, revision: u64
});
view!(Resolved<'a> => palette::ResolvedError { error: &'a str, replacement: Option<&'a str> });
view!(Item<'a> => palette::Action {
    id: &'a str, label: &'a str, description: &'a str, aliases: Vec<&'a str>, handle: &'a str,
    cells: Option<Vec<&'a str>>, status: bool, resolves: Option<Resolved<'a>>
});
view!(Column<'a> => palette::Column { header: &'a str, width: Option<u64>, max_lines: u64, explains: bool });
view!(InputOptions<'a> => palette::InputOptions {
    kind: &'a str, help: &'a str, error: &'a str, minimum: Option<i64>, maximum: Option<i64>
});
mod fields {
    use super::*;
    project_enum!(FormField<'a> => palette::Field {
        units {} single {} tuples {}
        named {
            Input<'a> { id: &'a str, label: &'a str, initial_value: &'a str, options: InputOptions<'a> },
            Text<'a> { id: &'a str, label: &'a str, initial_value: &'a str },
            Directory<'a> { id: &'a str, label: &'a str, initial_value: &'a str },
            Choice<'a> { id: &'a str, label: &'a str, options: Vec<&'a str>, initial_value: Option<&'a str> }
        }
    });
    impl SequenceItem for FormField<'_> {
        const MIN_SIZE: usize = 4;
    }
}
mod views {
    use super::*;
    project_enum!(PaletteView<'a> => palette::View {
        units {} single {} tuples {}
        named {
            Actions<'a> { title: &'a str, description: &'a str, actions: Vec<Item<'a>>, columns: Vec<Column<'a>>, source: Option<&'a str>, initial_query: &'a str },
            Form<'a> { title: &'a str, description: &'a str, fields: Vec<fields::FormField<'a>>, submit_label: &'a str, handle: &'a str, actions: Vec<Item<'a>>, confirmation: bool },
            Text<'a> { title: &'a str, text: &'a str }
        }
    });
}
project_enum!(PaletteReply<'a> => palette::Reply {
    units { Close } single {} tuples {}
    named {
        Fields<'a> { values: Strings<'a> }, Actions<'a> { actions: Vec<Item<'a>> },
        View<'a> { view: views::PaletteView<'a> },
        Complete<'a> { notification: &'a str, view: Option<views::PaletteView<'a>> },
        Return<'a> { to: u64, notification: &'a str, view: Option<views::PaletteView<'a>> }
    }
});
type Answer = Result<palette::Reply, String>;
project_enum!(PaletteResult<'a> => Answer {
    units {} single { Ok(PaletteReply<'a>), Err(&'a str) } tuples {} named {}
});
project_enum!(PaletteCommand<'a> => palette::Command {
    units {} single {} tuples {}
    named {
        Suspend<'a> { scope: Scope<'a>, suspended: bool },
        Register<'a> { id: &'a str, title: &'a str, registration: &'a str, static_actions: bool },
        Unregister<'a> { registration: &'a str },
        Reply<'a> { scope: Scope<'a>, result: PaletteResult<'a> },
        Close<'a> { scope: Scope<'a> }
    }
});
