#[derive(Debug, Default, PartialEq, Eq)]
pub enum WindowState {
    #[default]
    Opening,
    Visible,
    Closing {
        reopen: bool,
    },
    Tray,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Create,
    Focus,
    Wait,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CloseDecision {
    ExitImmediately,
    ConfirmActiveExit,
    Ignore,
}

impl WindowState {
    pub fn restore(&mut self) -> Action {
        match self {
            Self::Opening => Action::Wait,
            Self::Visible => Action::Focus,
            Self::Closing { reopen } => {
                *reopen = true;
                Action::Wait
            }
            Self::Tray => {
                *self = Self::Opening;
                Action::Create
            }
        }
    }

    pub fn begin_collapse(&mut self) -> bool {
        if *self != Self::Visible {
            return false;
        }
        *self = Self::Closing { reopen: false };
        true
    }

    pub fn last_window_closed(&mut self) -> Option<bool> {
        if let Self::Closing { reopen } = *self {
            *self = Self::Tray;
            Some(reopen)
        } else {
            None
        }
    }

    pub fn decide_close(&self, has_active_work: bool, force_exit: bool) -> CloseDecision {
        if force_exit {
            return CloseDecision::ExitImmediately;
        }
        if matches!(self, Self::Closing { .. }) {
            return CloseDecision::Ignore;
        }
        if has_active_work {
            CloseDecision::ConfirmActiveExit
        } else {
            CloseDecision::ExitImmediately
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_coalesces_restore_until_the_window_is_gone() {
        let mut s = WindowState::Visible;
        assert_eq!(s.restore(), Action::Focus);
        assert!(s.begin_collapse());
        assert!(!s.begin_collapse());
        assert_eq!(s.restore(), Action::Wait);
        assert_eq!(s.restore(), Action::Wait);
        assert_eq!(s.last_window_closed(), Some(true));
        assert_eq!(s.restore(), Action::Create);
        assert_eq!(s.restore(), Action::Wait);
    }

    #[test]
    fn only_tray_collapse_prevents_exit() {
        let mut s = WindowState::Visible;
        assert_eq!(s.last_window_closed(), None);
        assert!(s.begin_collapse());
        assert_eq!(s.last_window_closed(), Some(false));
        assert_eq!(s.restore(), Action::Create);
        assert_eq!(s.last_window_closed(), None);
    }

    #[test]
    fn close_decision_protects_active_work() {
        let mut s = WindowState::Visible;
        assert_eq!(s.decide_close(false, false), CloseDecision::ExitImmediately);
        assert_eq!(
            s.decide_close(true, false),
            CloseDecision::ConfirmActiveExit
        );
        assert_eq!(s.decide_close(true, true), CloseDecision::ExitImmediately);
        assert!(s.begin_collapse());
        assert_eq!(s.decide_close(true, false), CloseDecision::Ignore);
    }
}
