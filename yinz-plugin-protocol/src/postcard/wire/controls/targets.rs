use super::*;

impl<'a> Project<'a, Vec<u8>> for Bytes<'a> {
    fn project(bytes: &'a Vec<u8>) -> Result<Self> {
        check_bytes(bytes)?;
        Ok(Self(bytes))
    }
    fn guest(self) -> Result<Vec<u8>> {
        check_bytes(self.0)?;
        Ok(self.0.to_vec())
    }
}
fn check_bytes(bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() <= yinz_types::compact_bytes::MAX_BYTES,
        "write exceeds byte limit"
    );
    Ok(())
}

choices!(Motion => geometry::Direction { Left, Right, Up, Down });
choices!(ResizeAmount => geometry::Resize { Increase, Decrease });
view!(Strategy => geometry::ResizeStrategy {
    resize: ResizeAmount, direction: Option<Motion>, invert_on_boundaries: bool
});
choices!(OverlayType => d::OverlayKind { Dismissible, Modal });
view!(Overlay => d::OverlayPlacement {
    kind: OverlayType, coordinates: Option<Coordinates>, background_opacity: Option<u32>
});
project_enum!(LaunchTarget<'a> => command::PaneTarget {
    units { Local } single {} tuples {}
    named { Ssh<'a> { host: &'a str }, Bubblewrap<'a> { root: &'a str } }
});
view!(ProgramToRun<'a> => command::CommandToRun {
    path: &'a str, args: Vec<&'a str>, cwd: Option<&'a str>, target: LaunchTarget<'a>,
    remote_default_shell: bool
});
project_enum!(Checkout<'a> => command::GitCheckout {
    units { Current } single {} tuples {}
    named {
        NewBranch<'a> { branch: &'a str, base: &'a str },
        NewWorktree<'a> { branch: &'a str, base: &'a str, path: &'a str }
    }
});

view!(TabsLayout<'a> => tabs::PaneTabsLayout { tabs: Vec<Descriptor<'a>>, active: u64 });
project_enum!(TabsCommand<'a> => tabs::PaneTabsCommand {
    units {} single {} tuples {}
    named {
        Mount<'a> { pane_id: Pane, layout: TabsLayout<'a>, existing: u64 },
        Select { id: u64, index: u64 }, Focus { id: u64, bar: bool },
        Retry { id: u64, index: u64 }, CloseChild { id: u64, index: u64 }, Close { id: u64 }
    }
});
project_enum!(SplitChild<'a> => multipane::MultipaneChild {
    units {} single { Existing(Pane), Terminal(ProgramToRun<'a>) } tuples {}
    named { Plugin<'a> { url: &'a str, configuration: Strings<'a> } }
});
impl<'a> Project<'a, [multipane::MultipaneChild; 2]> for (SplitChild<'a>, SplitChild<'a>) {
    fn project(v: &'a [multipane::MultipaneChild; 2]) -> Result<Self> {
        Ok((SplitChild::project(&v[0])?, SplitChild::project(&v[1])?))
    }
    fn guest(self) -> Result<[multipane::MultipaneChild; 2]> {
        Ok([self.0.guest()?, self.1.guest()?])
    }
}
view!(CreateSplit<'a> => multipane::CreateMultipane {
    children: (SplitChild<'a>, SplitChild<'a>), placement: Overlay, split: Split,
    focus: Option<u64>, min_cells: u16
});
impl<'a> Project<'a, multipane::CreateMultipane> for Box<CreateSplit<'a>> {
    fn project(v: &'a multipane::CreateMultipane) -> Result<Self> {
        Ok(Box::new(CreateSplit::project(v)?))
    }
    fn guest(self) -> Result<multipane::CreateMultipane> {
        (*self).guest()
    }
}
view!(ChangeSplit => multipane::UpdateMultipane {
    id: u64, coordinates: Option<Coordinates>, split: Option<Split>, override_user_placement: bool,
    background_opacity: Option<u32>
});
view!(ReplaceChild<'a> => multipane::ReplaceMultipaneChild {
    id: u64, slot: u64, child: SplitChild<'a>
});

record!(@impl Rgb { red: u32, green: u32, blue: u32 });
impl Project<'_, (u8, u8, u8)> for Rgb {
    fn project(&(red, green, blue): &(u8, u8, u8)) -> Result<Self> {
        Ok(Self {
            red: red.into(),
            green: green.into(),
            blue: blue.into(),
        })
    }
    fn guest(self) -> Result<(u8, u8, u8)> {
        Ok((self.red.guest()?, self.green.guest()?, self.blue.guest()?))
    }
}
project_enum!(HighlightStyle => d::HighlightStyle {
    units { None, Emphasis0, Emphasis1, Emphasis2, Emphasis3, BackgroundEmphasis0,
        BackgroundEmphasis1, BackgroundEmphasis2, BackgroundEmphasis3 }
    single {} tuples {}
    named { CustomRgb { fg: Option<Rgb>, bg: Option<Rgb> }, CustomIndex { fg: Option<u32>, bg: Option<u32> } }
});
choices!(Layer => d::HighlightLayer { Hint, Tool, ActionFeedback });
view!(Highlight<'a> => d::RegexHighlight {
    pattern: &'a str, style: HighlightStyle, layer: Layer, context: Strings<'a>, on_hover: bool,
    bold: bool, italic: bool, underline: bool, tooltip_text: Option<&'a str>
});

// Recursion only through a budgeted sequence, as for Data/Child.
variants!(Tree { Pane(Pane), Row(Vec<(u32, Branch)>), Column(Vec<(u32, Branch)>), Stack(Vec<Pane>) });
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Branch(pub Tree);
impl<'a> Wire<'a> for Branch {
    fn read(r: &mut Reader<'a>, depth: usize) -> Result<Self> {
        Ok(Self(Tree::read(r, depth)?))
    }
    fn check(&self, b: &mut Budget, depth: usize) -> Result<()> {
        self.0.check(b, depth)
    }
    fn write_layout(out: &mut String) {
        out.push_str("@Tree");
    }
}
impl Tree {
    fn build(tree: &d::PaneTree, depth: usize, budget: &mut Budget) -> Result<Self> {
        use d::PaneTree::*;
        Ok(match tree {
            Pane(id) => Self::Pane(super::Pane::project(id)?),
            Stack(ids) => {
                budget.sequence::<super::Pane>(ids.len(), depth)?;
                Self::Stack(Vec::project(ids)?)
            },
            Row(children) | Column(children) => {
                budget.sequence::<(u32, Branch)>(children.len(), depth)?;
                let nodes = children
                    .iter()
                    .map(|(weight, child)| {
                        Ok((*weight, Branch(Self::build(child, depth + 1, budget)?)))
                    })
                    .collect::<Result<_>>()?;
                if matches!(tree, Row(_)) {
                    Self::Row(nodes)
                } else {
                    Self::Column(nodes)
                }
            },
        })
    }
}
impl Project<'_, d::PaneTree> for Tree {
    fn project(tree: &d::PaneTree) -> Result<Self> {
        Self::build(tree, 0, &mut Budget::default())
    }
    fn guest(self) -> Result<d::PaneTree> {
        let children = |nodes: Vec<(u32, Branch)>| {
            nodes
                .into_iter()
                .map(|(w, b)| Ok((w, b.0.guest()?)))
                .collect::<Result<_>>()
        };
        Ok(match self {
            Self::Pane(id) => d::PaneTree::Pane(id.guest()?),
            Self::Stack(ids) => d::PaneTree::Stack(ids.guest()?),
            Self::Row(nodes) => d::PaneTree::Row(children(nodes)?),
            Self::Column(nodes) => d::PaneTree::Column(children(nodes)?),
        })
    }
}
