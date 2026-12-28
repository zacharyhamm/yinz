//! Literal, display-only presentation of a live agent, matching the agents panel.
use super::{append, md, take_columns, terminal_width, MdLine, MdStyle};
use yinz_types::{agent::AgentState, data::PaneInfo};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentPresentation {
    pub project: String,
    pub branch: String,
    pub provider: String,
    pub settings: String,
    pub state: AgentState,
    pub host: Option<String>,
    pub bubblewrap: Option<String>,
    pub peer_session: Option<String>,
    pub pane_id: String,
    pub activity: String,
    pub last_reply: Option<yinz_bus::command_palette::AgentReplyPreview>,
    pub finished: bool,
    pub hook_flash: bool,
    pub focused: bool,
}

impl AgentPresentation {
    pub fn from_pane(pane: &PaneInfo) -> Option<Self> {
        let agent = pane.process.agent.as_ref()?;
        let provider = one_line(&agent.kind.replace('◆', ""));
        let state = pane.process.program_status.agent_state(agent.state);
        let activity = pane
            .process
            .program_status
            .current
            .as_ref()
            .and_then(|r| r.msg.as_deref())
            .or(match state {
                AgentState::Waiting => agent.waiting_on.as_deref(),
                AgentState::Busy => agent.detail.as_deref(),
                AgentState::Idle | AgentState::Exited => None,
            })
            .map(one_line)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| one_line(&pane.title));
        Some(Self {
            project: String::new(),
            branch: String::new(),
            provider: if provider.is_empty() {
                "agent".into()
            } else {
                provider
            },
            settings: one_line(&pane.process.agent_settings.summary()),
            state,
            host: pane.process.target.display().map(|host| one_line(&host)),
            bubblewrap: pane
                .process
                .target
                .bubblewrap_root()
                .map(|root| one_line(&root.to_string_lossy())),
            peer_session: None,
            pane_id: pane.id.legacy_parts().0.to_string(),
            activity,
            last_reply: None,
            finished: false,
            hook_flash: false,
            focused: false,
        })
    }

    /// Pane numbers are local to their Yinz session, independent of the SSH host.
    /// Keep the number intact and shorten the session before clipping the status glyph.
    pub(super) fn pane_tag(&self, width: usize) -> MdLine {
        let style = MdStyle {
            color: Some(3),
            ..Default::default()
        };
        let id = format!("[{}]", self.pane_id);
        let mut tag = MdLine::blank();
        if self.focused {
            tag = styled(
                "⌖ ",
                MdStyle {
                    bold: true,
                    color: Some(0),
                    ..Default::default()
                },
            );
        } else if let Some(session) = &self.peer_session {
            let room = width.saturating_sub(terminal_width(&id));
            let name = session.replace(char::is_control, " ");
            let label = format!("session:{name}");
            // On narrow cards give at least half the remaining row to the agent.
            let budget = (room / 2).max(2).min(room);
            if terminal_width(&label) < budget {
                tag = styled(&format!("{label} "), style);
            } else if budget > 1 {
                tag = styled(&name, style);
                if terminal_width(&name) >= budget {
                    ellipsize(&mut tag, budget - 1);
                }
                append(&mut tag, &MdLine::plain(" "));
            } else if budget == 1 {
                tag = styled("…", style);
            }
        }
        append(&mut tag, &styled(&id, style));
        tag
    }

    pub(super) fn lines(&self, width: usize, max_lines: usize) -> Vec<MdLine> {
        let (glyph, status, color) = yinz_terminal::ui::agent_title::status(self.state);
        let status = if self.finished { "finished" } else { status };
        let mut main = styled(
            glyph,
            MdStyle {
                bold: true,
                color: if self.state == AgentState::Busy && self.hook_flash {
                    Some(yinz_terminal::ui::agent_title::FLASH_COLOR)
                } else {
                    color
                },
                ..Default::default()
            },
        );
        append(
            &mut main,
            &styled(
                &format!(" {}", self.provider),
                MdStyle {
                    bold: true,
                    ..Default::default()
                },
            ),
        );
        append(
            &mut main,
            &styled(
                &format!("  {status}"),
                MdStyle {
                    color,
                    ..Default::default()
                },
            ),
        );
        let location = self
            .host
            .as_ref()
            .map(|host| format!(" @{host}"))
            .or_else(|| {
                self.bubblewrap
                    .as_ref()
                    .map(|root| format!(" Bubblewrap {root}"))
            });
        if let Some(location) = location {
            append(
                &mut main,
                &styled(
                    &location,
                    MdStyle {
                        color: Some(3),
                        ..Default::default()
                    },
                ),
            );
        }
        if !self.settings.is_empty() {
            append(
                &mut main,
                &styled(
                    &format!(" · {}", self.settings),
                    MdStyle {
                        dim: true,
                        ..Default::default()
                    },
                ),
            );
        }
        let tag = self.pane_tag(width);
        let max_lines = max_lines.clamp(1, 5);
        let reply = self.last_reply.as_ref().and_then(|reply| {
            let text = one_line(&reply.text);
            (max_lines > 1 && !text.is_empty()).then(|| {
                let style = MdStyle {
                    dim: true,
                    ..Default::default()
                };
                let mut line = styled(&format!("↳ {text}"), style);
                if reply.truncated || terminal_width(&line.text) > width {
                    ellipsize(&mut line, width);
                    line.styles.fill(style);
                }
                line
            })
        });
        // A question takes priority over the previous reply. At two rows, give
        // it the metadata row as well, even with a long SSH host or provider.
        let waiting = self.state == AgentState::Waiting && !self.activity.is_empty();
        let detail_lines = max_lines - usize::from(!waiting && reply.is_some());
        let fixed_identity =
            detail_lines == 1 || self.focused || self.peer_session.is_some() || waiting;
        let mut lines = Vec::new();
        let project = self.project.trim().replace(char::is_control, " ");
        let branch = self.branch.trim().replace(char::is_control, " ");
        let branch = if branch == "no branch" { "" } else { &branch };
        // A single row must retain the identity, including the right-aligned pane ID.
        if detail_lines > 1 + usize::from(waiting) && (!project.is_empty() || !branch.is_empty()) {
            let mut metadata = styled(
                &project,
                MdStyle {
                    bold: true,
                    color: Some(0),
                    ..Default::default()
                },
            );
            let separator = if project.is_empty() || branch.is_empty() {
                ""
            } else {
                " · "
            };
            append(
                &mut metadata,
                &styled(
                    &format!("{separator}{branch}"),
                    MdStyle {
                        color: Some(2),
                        ..Default::default()
                    },
                ),
            );
            lines.push(metadata);
        }
        let identity_rows = detail_lines - lines.len();
        if fixed_identity {
            fit_tag(&mut main, tag, width);
            lines.push(main);
        } else if !self.settings.is_empty() {
            // Fit the ID on the last visible identity row, even when settings wrap.
            lines.extend(wrap(&main, width, 0, identity_rows + 1));
            if lines.len() > detail_lines {
                lines.truncate(detail_lines);
                if let Some(last) = lines.last_mut() {
                    ellipsize(last, width);
                }
            } else if lines.len() < detail_lines
                && lines.last().is_some_and(|line| {
                    terminal_width(&line.text) + 2 + terminal_width(&tag.text) > width
                })
            {
                lines.push(MdLine::plain(""));
            }
            if let Some(last) = lines.last_mut() {
                fit_tag(last, tag, width);
            }
        } else {
            let gap = width.saturating_sub(terminal_width(&main.text) + terminal_width(&tag.text));
            append(&mut main, &MdLine::plain(" ".repeat(gap.max(2))));
            append(&mut main, &tag);
            lines.extend(wrap(&main, width, 0, identity_rows + 1));
        }
        // Don't replace the end of the pane number with an ellipsis for omitted activity.
        if lines.len() < detail_lines && !self.activity.is_empty() {
            let activity = styled(
                &self.activity,
                MdStyle {
                    bold: waiting,
                    color: waiting.then_some(1),
                    ..Default::default()
                },
            );
            lines.extend(wrap(&activity, width, 2, detail_lines + 1 - lines.len()));
        }
        let truncated = lines.len() > detail_lines;
        lines.truncate(detail_lines);
        if truncated && let Some(last) = lines.last_mut() {
            ellipsize(last, width);
        }
        for line in &mut lines {
            if terminal_width(&line.text) > width {
                ellipsize(line, width);
            }
        }
        if lines.len() < max_lines {
            lines.extend(reply);
        }
        lines
    }
}

fn fit_tag(line: &mut MdLine, mut tag: MdLine, width: usize) {
    let identity_width = width.saturating_sub(terminal_width(&tag.text) + 2);
    if identity_width == 0 {
        *line = MdLine::plain("");
    } else if terminal_width(&line.text) > identity_width {
        ellipsize(line, identity_width);
    }
    tag.text = take_columns(&tag.text, width);
    tag.styles.truncate(tag.text.chars().count());
    let gap = width.saturating_sub(terminal_width(&line.text) + terminal_width(&tag.text));
    append(line, &MdLine::plain(" ".repeat(gap)));
    append(line, &tag);
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn styled(text: &str, style: MdStyle) -> MdLine {
    MdLine {
        text: text.into(),
        styles: vec![style; text.chars().count()],
    }
}

fn wrap(line: &MdLine, width: usize, first_indent: usize, max_lines: usize) -> Vec<MdLine> {
    let mut block = md::MdBlock {
        chars: line
            .text
            .chars()
            .zip(line.styles.iter().copied())
            .map(|(ch, style)| md::StyledChar { ch, style })
            .collect(),
        ..Default::default()
    };
    let mut lines = Vec::new();
    while !block.chars.is_empty() && lines.len() < max_lines {
        let indent = if lines.is_empty() { first_indent } else { 2 }.min(width.saturating_sub(1));
        let mut next = md::render_block_head(&block, width.saturating_sub(indent), 1).remove(0);
        let consumed = next.text.chars().count();
        block.chars.drain(..consumed);
        let spaces = block.chars.iter().take_while(|ch| ch.ch == ' ').count();
        block.chars.drain(..spaces);
        next = next.indent(indent);
        lines.push(next);
    }
    lines
}

fn ellipsize(line: &mut MdLine, width: usize) {
    if width == 0 {
        *line = MdLine::plain("");
        return;
    }
    line.text = take_columns(&line.text, width.saturating_sub(1));
    line.styles.truncate(line.text.chars().count());
    let style = line.styles.last().copied().unwrap_or_default();
    append(line, &styled("…", style));
}
