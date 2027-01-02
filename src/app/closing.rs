//! Closing panes, tabs and the window, and asking first if the settings say so.

use super::*;

/// What is about to close. By id, as tabs can come and go while the question is open.
pub(super) enum Closing {
    Window,
    Quit,
    Tab(u64),
    Tabs(Vec<u64>),
    Pane(u64, PaneId),
    /// A pane that takes its tab along
    LastPane(u64),
    Panes(u64, Vec<PaneId>),
}

impl Closing {
    /// The question, and the button that says yes.
    pub(super) fn question(&self) -> (&'static str, &'static str) {
        match self {
            Closing::Window | Closing::Quit => ("Do you want to close all tabs?", "Close all"),
            Closing::Tab(_) | Closing::LastPane(_) => ("Do you want to close this tab?", "Close tab"),
            Closing::Tabs(_) => ("Do you want to close these tabs?", "Close tabs"),
            Closing::Pane(..) => ("Do you want to close this pane?", "Close pane"),
            Closing::Panes(..) => ("Do you want to close these panes?", "Close panes"),
        }
    }
}

impl App {
    /// The terminals that would go.
    pub(super) fn panes_in<'a>(&'a self, c: &'a Closing) -> impl Iterator<Item = &'a Pane> {
        let goes = move |tab: u64, pane: PaneId| match c {
            Closing::Window | Closing::Quit => true,
            Closing::Tab(t) | Closing::LastPane(t) => tab == *t,
            Closing::Tabs(ts) => ts.contains(&tab),
            Closing::Pane(t, p) => tab == *t && pane == *p,
            Closing::Panes(t, ps) => tab == *t && ps.contains(&pane),
        };
        self.tabs.iter().flat_map(move |t| t.panes.values().filter(move |p| goes(t.id, p.id)))
    }

    pub(super) fn asks_before(&self, c: &Closing) -> bool {
        // Nothing to close, so nothing to ask
        if matches!(c, Closing::Tabs(ids) if ids.is_empty()) || matches!(c, Closing::Panes(_, ids) if ids.is_empty()) {
            return false;
        }
        match self.settings.globals.confirm_on_close {
            ConfirmOnClose::Never => false,
            ConfirmOnClose::Always => true,
            ConfirmOnClose::Automatic => match c {
                Closing::Window | Closing::Tab(_) => self.panes_in(c).count() > 1,
                Closing::Quit | Closing::Tabs(_) | Closing::Panes(..) => true,
                Closing::Pane(..) | Closing::LastPane(_) => false,
            },
        }
    }

    pub(super) fn close(&mut self, ctx: &egui::Context, c: Closing) {
        if self.asks_before(&c) {
            self.dialog = Some(Dialog::Close { what: c, never: false });
            ctx.request_repaint();
        } else {
            self.close_now(ctx, &c);
        }
    }

    pub(super) fn close_now(&mut self, ctx: &egui::Context, c: &Closing) {
        let at = |s: &Self, id: u64| s.tabs.iter().position(|t| t.id == id);
        match c {
            Closing::Window | Closing::Quit => {
                self.quitting = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Closing::Tab(id) | Closing::LastPane(id) => {
                if let Some(i) = at(self, *id) {
                    self.close_tab(i);
                }
            }
            Closing::Tabs(ids) => {
                for id in ids.iter().rev() {
                    if let Some(i) = at(self, *id) {
                        self.close_tab(i);
                    }
                }
            }
            Closing::Pane(tab, pane) => self.close_panes(*tab, &[*pane]),
            Closing::Panes(tab, panes) => self.close_panes(*tab, panes),
        }
    }

    fn close_panes(&mut self, tab: u64, panes: &[PaneId]) {
        for p in panes {
            // One that ended by itself meanwhile must not take the rest of the tab along
            if let Some(i) = self.tabs.iter().position(|t| t.id == tab && t.panes.contains_key(p)) {
                self.close_pane(i, *p);
            }
        }
    }

    /// "Don't ask me again"
    pub(super) fn never_ask(&mut self, ctx: &egui::Context) {
        let mut new = self.settings.clone();
        let mut user = new.user.clone();
        user["warning.confirmOnClose"] = "never".into();
        let saved = if new.broken { Err("There is a mistake in settings.json. Fix that first.".into()) } else { new.save(user) };
        match saved {
            Ok(()) => self.apply_settings(ctx, new),
            Err(e) => {
                self.settings_changed.store(true, Relaxed);
                self.toast(e);
            }
        }
    }
}
