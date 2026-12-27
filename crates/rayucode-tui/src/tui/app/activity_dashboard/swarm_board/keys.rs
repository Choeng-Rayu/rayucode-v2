//! Keys and mouse of the board.

use super::super::{DashboardInlineAction, DashboardStopTarget};
use super::needs::{NeedItem, NeedKind};
use super::{Board, Item, view};
use crate::protocol::{PeekTarget, PermissionDecision};
use crate::tui::app::App;
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use rayucode_tui_render::activity_dashboard::ActivityTab;
use rayucode_tui_render::layout::point_in_rect;
use rayucode_tui_render::swarm_board::SwarmBoardLayout;

/// The Latin letter on the key that gives a Khmer one, so that keys work without
/// changing the keyboard first.
pub(in crate::tui::app::activity_dashboard) fn latin_key(code: KeyCode) -> KeyCode {
    let KeyCode::Char(ch) = code else {
        return code;
    };
    KeyCode::Char(match ch {
        'យ' => 'y',
        'ា' => 'a',
        'ន' => 'n',
        'រ' => 'r',
        'ខ' => 'x',
        'ោ' => 'o',
        'ម' => 'm',
        'ថ' => 'f',
        'ង' => 'g',
        '្' => 'j',
        'ក' => 'k',
        'ឆ' => 'q',
        '៊' => '/',
        '១'..='៨' => char::from(b'1' + (ch as u32 - '១' as u32) as u8),
        _ => ch,
    })
}

impl App {
    fn board_layout(&self) -> SwarmBoardLayout {
        view::lock(&self.activity_dashboard.board.frame)
            .layout
            .clone()
    }

    fn board_part(&self) -> ActivityTab {
        self.activity_dashboard.active_tab
    }

    /// A key while a part of the board is open. Returns `false` for the keys
    /// that work in the lists too, such as those that change the tab.
    pub(in crate::tui::app::activity_dashboard) fn handle_board_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return true;
        }
        match code {
            KeyCode::Esc => self.leave_board_step(),
            KeyCode::Up | KeyCode::Char('k') => self.move_board_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_board_cursor(1),
            KeyCode::Left => self.move_sideways(-1),
            KeyCode::Right => self.move_sideways(1),
            KeyCode::Home | KeyCode::Char('g') => self.move_board_cursor(isize::MIN),
            KeyCode::End | KeyCode::Char('G') => self.move_board_cursor(isize::MAX),
            KeyCode::PageUp => self.scroll_board_pane(-self.pane_page()),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_board_pane(self.pane_page()),
            KeyCode::Char('K') => self.scroll_board_pane(-3),
            KeyCode::Char('J') => self.scroll_board_pane(3),
            KeyCode::Char('y') => self.answer(PermissionDecision::Allow),
            KeyCode::Char('a') => self.answer(PermissionDecision::AllowAlways),
            KeyCode::Char('n') => self.answer(PermissionDecision::Deny),
            KeyCode::Enter => self.enlarge_board_pane(),
            KeyCode::Char('f') => self.toggle_board_follow(),
            KeyCode::Char('m') => self.write_to_chosen_agent(),
            KeyCode::Char('o') => self.open_chosen_chat(),
            KeyCode::Char('r') => self.retry_chosen_agent(),
            KeyCode::Char('x') => self.end_chosen_agent(),
            _ => return false,
        }
        true
    }

    /// Esc goes back one step: from the enlarged text, from the filter, and then
    /// from the board.
    fn leave_board_step(&mut self) {
        let dashboard = &mut self.activity_dashboard;
        if dashboard.board.enlarged {
            dashboard.board.enlarged = false;
            dashboard.board.scroll = 0;
        } else if !dashboard.filter_query.is_empty() {
            dashboard.filter_query.clear();
        } else {
            self.close_activity_dashboard();
        }
    }

    fn answer(&mut self, decision: PermissionDecision) {
        if let Err(why_not) = self.answer_marked_need(decision) {
            self.board_notice(why_not);
        }
    }

    fn move_board_cursor(&mut self, by: isize) {
        self.activity_dashboard.status_banner = None;
        let board = self.board();
        match self.board_part() {
            ActivityTab::Board => {
                let rows: Vec<Item> = board.items().collect();
                let Some(last) = rows.len().checked_sub(1) else {
                    return;
                };
                let state = &mut self.activity_dashboard.board;
                let place = state
                    .cursor
                    .as_ref()
                    .and_then(|c| rows.iter().position(|r| r == c));
                let place = place.unwrap_or(last).saturating_add_signed(by).min(last);
                let item = rows[place].clone();
                if let Item::Need(need) = &item {
                    state.marked = Some(need.clone());
                }
                // On the newest post the board goes along with new ones again.
                let newest = place == last && matches!(item, Item::Post(_));
                state.cursor = (!newest).then_some(item);
                state.scroll = 0;
            }
            _ => {
                let ids = self.agent_ids(&board);
                let Some(last) = ids.len().checked_sub(1) else {
                    return;
                };
                let place = self.chosen_agent(&ids).unwrap_or(0);
                let place = place.saturating_add_signed(by).min(last);
                self.choose_agent(ids[place].clone());
            }
        }
    }

    /// Left and right mark another question, and in the graph the neighbor.
    fn move_sideways(&mut self, by: isize) {
        if self.board_part() == ActivityTab::Graph {
            self.move_board_cursor(by);
            return;
        }
        let board = self.board();
        let Some(last) = board.needs.len().checked_sub(1) else {
            return;
        };
        let place = board.marked.saturating_add_signed(by).min(last);
        let need = board.needs[place].kind.clone();
        let state = &mut self.activity_dashboard.board;
        if matches!(state.cursor, Some(Item::Need(_))) {
            state.cursor = Some(Item::Need(need.clone()));
            state.scroll = 0;
        }
        state.marked = Some(need);
    }

    fn choose_agent(&mut self, id: String) {
        let state = &mut self.activity_dashboard.board;
        if state.agent.as_deref() == Some(&id) {
            return;
        }
        state.agent = Some(id);
        state.scroll = 0;
        self.follow_chosen_agent(true);
    }

    /// Ask the server for the live view of the chosen agent.
    pub(in crate::tui::app::activity_dashboard) fn follow_chosen_agent(&mut self, soon: bool) {
        let target = match self.board_part() {
            ActivityTab::Agents | ActivityTab::Graph => {
                let board = self.board();
                let ids = self.agent_ids(&board);
                let chosen = self.chosen_agent(&ids).and_then(|place| ids.get(place));
                chosen
                    .filter(|id| board.crew.place(id).is_some())
                    .map(|id| PeekTarget::Session {
                        session_id: id.clone(),
                    })
            }
            _ => None,
        };
        self.schedule_peek(target, soon);
    }

    fn pane_page(&self) -> isize {
        self.board_layout().pane_rows.saturating_sub(2).max(1) as isize
    }

    fn scroll_board_pane(&mut self, by: isize) {
        let layout = self.board_layout();
        let last = layout.pane_lines.saturating_sub(layout.pane_rows);
        let live = self.board_part() != ActivityTab::Board;
        let dashboard = &mut self.activity_dashboard;
        let from = if live && dashboard.peek_follow {
            last
        } else {
            dashboard.board.scroll.min(last)
        };
        dashboard.board.scroll = from.saturating_add_signed(by).min(last);
        if live {
            // At the end it goes along with new lines again.
            dashboard.peek_follow = by > 0 && dashboard.board.scroll == last;
        }
    }

    fn enlarge_board_pane(&mut self) {
        let nothing_to_read =
            self.board_part() == ActivityTab::Board && self.board_layout().pane.is_empty();
        let state = &mut self.activity_dashboard.board;
        state.enlarged = !state.enlarged && !nothing_to_read;
        state.scroll = 0;
    }

    fn toggle_board_follow(&mut self) {
        if self.board_part() == ActivityTab::Board {
            let state = &mut self.activity_dashboard.board;
            let newest = state.posts.items().last().map(|post| post.number);
            state.cursor = match (&state.cursor, newest) {
                (None, Some(newest)) => Some(Item::Post(newest)),
                _ => None,
            };
        } else {
            // Without following, the view stays where it is.
            let layout = self.board_layout();
            let dashboard = &mut self.activity_dashboard;
            dashboard.board.scroll = layout.pane_lines.saturating_sub(layout.pane_rows);
            dashboard.peek_follow = !dashboard.peek_follow;
        }
    }

    /// The agent that keys like `m` are about: the chosen one, or the one that
    /// the chosen row comes from. This chat itself only if there is no other.
    pub(in crate::tui::app::activity_dashboard) fn agent_in_question(
        &self,
    ) -> Option<(String, String)> {
        let board = self.board();
        let here = self.current_activity_session_id();
        let named = |id: &str| {
            let member = board.crew.get(id)?;
            Some((id.to_string(), member.name.clone()))
        };
        if self.board_part() != ActivityTab::Board {
            let ids = self.agent_ids(&board);
            return named(ids.get(self.chosen_agent(&ids)?)?);
        }
        let state = &self.activity_dashboard.board;
        let newest = board.posts.last().map(|number| Item::Post(*number));
        match state.cursor.clone().or(newest)? {
            Item::Need(kind) => {
                let need = board.needs.iter().find(|need| need.kind == kind)?;
                named(&need.agent)
            }
            Item::Post(number) => {
                let post = state.posts.get(number)?;
                let people = std::iter::once(&post.from).chain(&post.to);
                let mut others = people.filter(|agent| agent.session_id != here);
                others.find_map(|agent| named(&agent.session_id))
            }
        }
    }

    fn write_to_chosen_agent(&mut self) {
        let Some((agent, name)) = self.agent_in_question() else {
            self.board_notice("Choose an agent to write to under Agents");
            return;
        };
        if agent == self.current_activity_session_id() {
            self.board_notice("This chat is with that agent. Esc brings you back to it");
            return;
        }
        let swarm = self.swarm_id_for_session_target(&agent);
        self.activity_dashboard.status_banner = None;
        self.activity_dashboard.inline_action = Some(DashboardInlineAction::DmInput {
            target_session_id: agent,
            target_swarm: swarm,
            target_label: name,
            buffer: String::new(),
        });
    }

    fn open_chosen_chat(&mut self) {
        match self.agent_in_question() {
            Some((agent, name)) => self.open_chat_of(agent, name),
            None => self.board_notice("Choose an agent under Agents to open its chat"),
        }
    }

    /// The agent in trouble that `r` and `x` are about: the marked one, or the
    /// only one.
    fn agent_to_help(&self) -> Option<(String, String)> {
        if self.board_part() != ActivityTab::Board {
            return self.agent_in_question();
        }
        let board = self.board();
        let troubled = |need: &NeedItem| match &need.kind {
            NeedKind::Trouble(agent) => Some(agent.clone()),
            _ => None,
        };
        let marked = board.needs.get(board.marked).and_then(troubled);
        let mut all = board.needs.iter().filter_map(troubled);
        let agent = marked.or(match (all.next(), all.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        })?;
        let name = board.crew.get(&agent)?.name.clone();
        Some((agent, name))
    }

    fn retry_chosen_agent(&mut self) {
        let Some((agent, name)) = self.agent_to_help() else {
            let needs = self.board().needs;
            let troubled = |need: &NeedItem| matches!(need.kind, NeedKind::Trouble(_));
            self.board_notice(if needs.iter().any(troubled) {
                "Choose the agent first, with ← and →"
            } else {
                "Nobody is in trouble"
            });
            return;
        };
        let (members, _) = self.board_members();
        let member = members.iter().find(|member| member.session_id == agent);
        if member.is_some_and(super::super::member_is_retryable) {
            self.try_again(&agent, name);
        } else {
            self.board_notice(format!("{name} is not in trouble"));
        }
    }

    fn end_chosen_agent(&mut self) {
        let Some((agent, name)) = self.agent_to_help() else {
            self.board_notice("Choose the agent to end under Agents");
            return;
        };
        if self
            .board()
            .crew
            .main()
            .is_some_and(|main| main.status.session_id == agent)
        {
            self.board_notice("The main agent can only be stopped in its chat");
            return;
        }
        self.activity_dashboard.status_banner = None;
        self.activity_dashboard.inline_action = Some(DashboardInlineAction::ConfirmStop {
            target: DashboardStopTarget::SwarmWorker { session_id: agent },
            label: name,
        });
    }

    pub(in crate::tui::app::activity_dashboard) fn handle_board_mouse(
        &mut self,
        mouse: MouseEvent,
    ) -> bool {
        let layout = self.board_layout();
        let at = |area| point_in_rect(mouse.column, mouse.row, area);
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = mouse.kind == MouseEventKind::ScrollDown;
                let step = Self::configured_mouse_scroll_base() as isize;
                if at(layout.pane) {
                    self.scroll_board_pane(if down { step } else { -step });
                } else if self.activity_dashboard.inline_action.is_none() {
                    self.move_board_cursor(if down { 1 } else { -1 });
                }
            }
            MouseEventKind::Down(MouseButton::Left)
                if self.activity_dashboard.inline_action.is_none() =>
            {
                if let Some((_, tab)) = layout.tabs.iter().find(|(area, _)| at(*area)) {
                    self.open_dashboard_tab(*tab);
                } else if let Some((_, place)) = layout.needs.iter().find(|(area, _)| at(*area)) {
                    self.click_need(*place);
                } else if let Some((_, place)) = layout.nodes.iter().find(|(area, _)| at(*area)) {
                    self.click_agent(*place);
                } else if at(layout.list) {
                    let place = layout.first + usize::from(mouse.row - layout.list.y);
                    match self.board_part() {
                        ActivityTab::Board => self.click_post(place),
                        ActivityTab::Agents => self.click_agent(place),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        false
    }

    fn click_need(&mut self, place: usize) {
        let need = self.board().needs.get(place).map(|need| need.kind.clone());
        let part = self.board_part();
        let state = &mut self.activity_dashboard.board;
        if part == ActivityTab::Board {
            state.cursor = need.clone().map(Item::Need);
            state.scroll = 0;
        }
        state.marked = need;
    }

    fn click_post(&mut self, place: usize) {
        let posts = self.board().posts;
        if let Some(number) = posts.get(place) {
            let state = &mut self.activity_dashboard.board;
            state.cursor = (posts.last() != Some(number)).then_some(Item::Post(*number));
            state.scroll = 0;
        }
    }

    fn click_agent(&mut self, place: usize) {
        let ids = self.agent_ids(&self.board());
        if let Some(id) = ids.get(place) {
            self.choose_agent(id.clone());
        }
    }
}

impl Board {
    /// All rows that the cursor can be on, from top to bottom.
    fn items(&self) -> impl Iterator<Item = Item> {
        let needs = self.needs.iter().map(|need| Item::Need(need.kind.clone()));
        needs.chain(self.posts.iter().map(|number| Item::Post(*number)))
    }
}
