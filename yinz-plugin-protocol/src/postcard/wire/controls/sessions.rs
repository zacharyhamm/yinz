use super::*;
// Session and action placements have distinct frozen tag tables.
mod tags {
    pub(super) use super::super::super::tags::{
        Machine, Switch, SwitchResult, WarpPlacement as Placement,
    };
}

choices!(Placement => d::WarpPlacement { NewTab, FocusedTab, Floating });
view!(Connection<'a> => d::ConnectToSession {
    name: Option<&'a str>, tab_position: Option<u64>, pane_id: Option<Pane>,
    layout: Option<Layout<'a>>, cwd: Option<&'a str>, tab_incarnation: Option<&'a str>
});
project_enum!(Machine<'a> => session::Destination {
    units { CurrentServer, Local } single { Remote(&'a str) } tuples {} named {}
});
view!(Bookmark<'a> => session::Bookmark { destination: Machine<'a>, name: &'a str, slot: u32 });
view!(DestinationTarget<'a> => session::SwitchTarget {
    destination: Machine<'a>, name: &'a str, saved: bool
});
project_enum!(Switch<'a> => session::SwitchRequest {
    units { ListBookmarks }
    single { RemoveBookmark(Bookmark<'a>), Status(&'a str), Commit(&'a str), Cancel(&'a str) }
    tuples {}
    named {
        Prepare<'a> { id: &'a str, target: DestinationTarget<'a> },
        ListRemote<'a> { id: &'a str, host: &'a str },
        NewRemote<'a> { id: &'a str, host: &'a str, name: Option<&'a str> },
        ManageBookmarks { refresh: bool },
        AssignBookmark<'a> { bookmark: Bookmark<'a>, expected: Option<Bookmark<'a>> },
        MoveBookmark<'a> { bookmark: Bookmark<'a>, slot: u32, expected: Option<Bookmark<'a>> }
    }
});

view!(SessionEntry<'a> => session::Entry {
    destination: Machine<'a>, name: Option<&'a str>, status: &'a str, current: bool, saved: bool
});
view!(Inventory<'a> => session::Inventory {
    current_machine: Machine<'a>, entries: Vec<SessionEntry<'a>>, bookmarks: Vec<Bookmark<'a>>,
    current_server_only: bool, supports_remote_session_listing: bool, supports_reserved_local_bookmark: bool
});
project_enum!(SwitchResult<'a> => session::ClientReply {
    units { Pending, Ready, Complete } single { Inventory(Inventory<'a>) } tuples {}
    named { RemoteSessions<'a> { id: &'a str, host: &'a str, entries: Vec<SessionEntry<'a>> } }
});
view!(Snapshot<'a> => d::SessionListSnapshot {
    live_sessions: Vec<SessionV1<'a>>, resurrectable_sessions: Vec<(&'a str, (u64, u32))>
});
// The public orphan report maps both running and signal exits to null.
impl Project<'_, Option<Option<i32>>> for Option<i32> {
    fn project(v: &Option<Option<i32>>) -> Result<Self> {
        Ok(v.flatten())
    }
    fn guest(self) -> Result<Option<Option<i32>>> {
        Ok(self.map(Some))
    }
}
view!(Orphan<'a> => d::OrphanedPane {
    host_id: &'a str, session_name: Option<&'a str>, command: &'a str, cwd: Option<&'a str>,
    child_pid: Option<u32>, started_at_unix: u64, exit_status: Option<i32>, buffered_bytes: u64
});
