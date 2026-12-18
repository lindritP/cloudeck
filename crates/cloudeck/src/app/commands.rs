//! What a view shows and does, as AWS CLI commands: a window to read them and copy one.

use cloudeck_core::{
    catalog, cli,
    guard::Risk,
    model::{LogSource, Target},
    resource::{Item, Kind, Scope},
};
use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};

use super::{App, Effect, NoticeKind, Overlay, Pending, View};

/// A command as it is shown: the line for a shell, and what to know before running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub line: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRow {
    /// What the command does: the list, the details, or the label of an action.
    pub label: String,
    /// The risk of the action it stands for; it decides the colour of the label.
    pub risk: Option<Risk>,
    pub command: Shown,
}

#[derive(Debug)]
pub struct Commands {
    pub rows: Vec<CommandRow>,
    pub selected: usize,
    /// The first line on screen, kept while drawing.
    pub scroll: u16,
}

impl Commands {
    fn move_by(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }
}

impl App {
    /// `command` with the session's profile and the region a request about `scope` goes to.
    pub fn shown(&self, scope: &Scope, command: cli::Command) -> Option<Shown> {
        let session = self.session.as_ref()?;
        let target = Target {
            profile: session.profile.clone(),
            region: catalog::region_of(scope, &session.region).to_owned(),
        };
        Some(Shown {
            line: command.line(&target),
            note: command.note,
        })
    }

    /// The command that does what `pending` does, with what was typed so far.
    pub(super) fn command_of(&self, pending: &Pending) -> Option<Shown> {
        let command = cli::action(
            pending.kind,
            &pending.scope,
            &pending.item,
            &pending.spec,
            &pending.inputs,
            self.now,
        )?;
        self.shown(&pending.scope, command)
    }

    fn row(
        &self,
        label: String,
        risk: Option<Risk>,
        scope: &Scope,
        command: Option<cli::Command>,
    ) -> Option<CommandRow> {
        Some(CommandRow {
            label,
            risk,
            command: self.shown(scope, command?)?,
        })
    }

    /// The details of `item` and each of its actions, with the values the forms start with.
    fn rows_of(&self, kind: Kind, scope: &Scope, item: &Item) -> Vec<CommandRow> {
        let details = self.row(
            format!("details of {}", item.name),
            None,
            scope,
            cli::resource(kind, scope, item),
        );
        let actions = catalog::actions(kind, scope, item)
            .into_iter()
            .filter_map(|spec| {
                let inputs: Vec<String> = spec
                    .fields
                    .iter()
                    .map(|field| field.default.clone())
                    .collect();
                let command = cli::action(kind, scope, item, &spec, &inputs, self.now);
                self.row(spec.label.to_owned(), spec.risk, scope, command)
            });
        details.into_iter().chain(actions).collect()
    }

    /// The commands of the view on top.
    fn commands(&self) -> Vec<CommandRow> {
        match self.view() {
            View::Services(services) => services
                .rows
                .get(services.selected)
                .and_then(|row| {
                    let info = catalog::info(row.kind);
                    self.row(
                        format!("{} {}", info.service, info.title),
                        None,
                        &Scope::Region,
                        cli::list(row.kind, &Scope::Region, self.now),
                    )
                })
                .into_iter()
                .collect(),
            View::List(list) => {
                let mut rows: Vec<CommandRow> = self
                    .row(
                        list.title.clone(),
                        None,
                        &list.scope,
                        cli::list(list.kind, &list.scope, self.now),
                    )
                    .into_iter()
                    .collect();
                if let Some(item) = list.selected_item() {
                    rows.extend(self.rows_of(list.kind, &list.scope, item));
                }
                rows
            }
            View::Details(details) => self.rows_of(details.kind, &details.scope, &details.item),
            View::Logs(logs) => {
                let command = match &logs.source {
                    LogSource::CloudWatch { group, .. } if logs.live => Some(cli::live_tail(group)),
                    source => cli::logs(
                        source,
                        logs.minutes(),
                        (logs.is_cloudwatch() && !logs.pattern.is_empty())
                            .then_some(logs.pattern.as_str()),
                    ),
                };
                self.row(self.view().title(), None, &Scope::Region, command)
                    .into_iter()
                    .collect()
            }
            View::Compare(compare) => compare
                .sides
                .iter()
                .filter_map(|side| {
                    self.row(
                        format!("details of {}", side.item.name),
                        None,
                        &side.scope,
                        cli::resource(compare.kind, &side.scope, &side.item),
                    )
                })
                .collect(),
        }
    }

    pub(super) fn open_commands(&mut self) -> Vec<Effect> {
        let rows = self.commands();
        if rows.is_empty() {
            self.notify(
                NoticeKind::Info,
                "There is no AWS CLI command for this".into(),
            );
        } else {
            self.overlay = Some(Overlay::Commands(Commands {
                rows,
                selected: 0,
                scroll: 0,
            }));
        }
        vec![]
    }

    pub(super) fn on_commands_key(&mut self, mut commands: Commands, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'C') => return vec![],
            KeyCode::Char('j') | KeyCode::Down => commands.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => commands.move_by(-1),
            KeyCode::Char('g') | KeyCode::Home => commands.selected = 0,
            KeyCode::Char('G') | KeyCode::End => commands.move_by(isize::MAX),
            KeyCode::Char('y') | KeyCode::Enter => {
                let line = commands
                    .rows
                    .get(commands.selected)
                    .map(|row| row.command.line.clone());
                self.overlay = Some(Overlay::Commands(commands));
                return match line {
                    Some(line) => {
                        self.notify(NoticeKind::Info, "Copied the command".into());
                        vec![Effect::Copy(line)]
                    }
                    None => vec![],
                };
            }
            _ => {}
        }
        self.overlay = Some(Overlay::Commands(commands));
        vec![]
    }

    /// The wheel chooses; a click beside the window closes it.
    pub(super) fn on_commands_mouse(
        &mut self,
        mut commands: Commands,
        mouse: MouseEvent,
        outside: bool,
    ) -> Vec<Effect> {
        match mouse.kind {
            MouseEventKind::ScrollDown => commands.move_by(1),
            MouseEventKind::ScrollUp => commands.move_by(-1),
            MouseEventKind::Down(_) if outside => return vec![],
            _ => {}
        }
        self.overlay = Some(Overlay::Commands(commands));
        vec![]
    }
}
