//! Source identity policy, independent of toolkit and IPC side effects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Other,
    X11 {
        identity: usize,
        xid: u32,
        mapped: bool,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Wait,
    Ordinary,
    Claim(u32),
    Keep,
    Stop,
}
#[derive(Default)]
pub(super) struct Pin {
    source: Option<(usize, u32)>,
    claimed: bool,
    terminal: bool,
    stopped: bool,
}
impl Pin {
    pub(super) fn stopped(&self) -> bool {
        self.stopped
    }
    pub(super) fn cancel(&mut self) {
        self.terminal = true;
        self.stopped = true;
    }
    pub(super) fn observe(&mut self, source: Option<Source>, expired: bool) -> Action {
        if self.terminal {
            return Action::Keep;
        }
        if let Some((identity, xid)) = self.source {
            if !matches!(source, Some(Source::X11 { identity: now, xid: id, .. }) if now == identity && id == xid)
            {
                self.cancel();
                return Action::Stop;
            }
        }
        if !self.claimed && expired {
            self.cancel();
            return Action::Stop;
        }
        match source {
            None => Action::Wait,
            Some(Source::Other) => {
                self.terminal = true;
                Action::Ordinary
            }
            Some(Source::X11 {
                identity,
                xid,
                mapped,
            }) => {
                if identity == 0 || xid == 0 {
                    self.cancel();
                    return Action::Stop;
                }
                self.source = Some((identity, xid));
                if self.claimed {
                    Action::Keep
                } else if mapped {
                    self.claimed = true;
                    Action::Claim(xid)
                } else {
                    Action::Wait
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn source(identity: usize, xid: u32, mapped: bool) -> Option<Source> {
        Some(Source::X11 {
            identity,
            xid,
            mapped,
        })
    }
    #[test]
    fn waits_for_actual_mapping_and_claims_once() {
        let mut p = Pin::default();
        assert_eq!(p.observe(None, false), Action::Wait);
        assert_eq!(p.observe(source(3, 7, false), false), Action::Wait);
        assert_eq!(p.observe(source(3, 7, true), false), Action::Claim(7));
        assert_eq!(p.observe(source(3, 7, true), true), Action::Keep);
        assert_eq!(p.observe(source(3, 7, false), true), Action::Keep);
    }
    #[test]
    fn replacement_before_map_or_after_claim_is_terminal() {
        for mapped in [false, true] {
            for next in [
                None,
                Some(Source::Other),
                source(4, 7, true),
                source(3, 8, true),
            ] {
                let mut p = Pin::default();
                p.observe(source(3, 7, mapped), false);
                assert_eq!(p.observe(next, false), Action::Stop);
                assert!(p.stopped());
                assert_eq!(p.observe(source(3, 7, true), false), Action::Keep);
            }
        }
    }
    #[test]
    fn unsupported_backend_resolves_normal_without_x11_claim() {
        let mut p = Pin::default();
        assert_eq!(p.observe(Some(Source::Other), false), Action::Ordinary);
        assert_eq!(p.observe(source(3, 7, true), false), Action::Keep);
    }
    #[test]
    fn expiry_invalid_ids_and_explicit_cancel_fail_closed() {
        for s in [source(0, 7, true), source(3, 0, true)] {
            let mut p = Pin::default();
            assert_eq!(p.observe(s, false), Action::Stop);
        }
        let mut p = Pin::default();
        assert_eq!(p.observe(None, true), Action::Stop);
        let mut p = Pin::default();
        p.cancel();
        assert!(p.stopped());
        assert_eq!(p.observe(source(3, 7, true), false), Action::Keep);
    }
}
