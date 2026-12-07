//! DAVE end-to-end encryption for one call, on top of `davey` (see ARCHITECTURE.md, "Voice and DAVE").
//!
//! [`Dave::handle`] takes each voice gateway message and returns what to send back. The flow follows
//! the DAVE protocol spec and libdave's session manager:
//! * protocol version > 0 at session start, or Prepare Epoch with epoch 1: (re)create the local
//!   group and send a key package (op 26);
//! * external sender (op 25) is installed; proposals (op 27) from it produce our commit (+ welcome)
//!   (op 28) for members the gateway announced in op 11;
//! * an announced commit (op 29) or a welcome (op 30) moves us to the new epoch, staged until
//!   Execute Transition (op 22); we answer Transition Ready (op 23) unless the transition id is 0
//!   (apply at once);
//! * a commit or welcome we cannot process is reported (op 31) and we start over with a new key package;
//! * a downgrade to version 0 (op 21) switches to passthrough (unencrypted frames accepted).

use std::collections::HashSet;
use std::num::NonZeroU16;

use davey::{DaveSession, MediaType, ProposalsOperationType};

use crate::conn::Out;
use crate::proto::{self, Incoming};

pub struct Dave {
    user_id: u64,
    channel_id: u64,
    session: Option<DaveSession>,
    /// 0 = transport-only (passthrough).
    version: u16,
    /// Users the gateway says are in the call (op 11 / op 13), plus us: the only ones we accept in commits.
    members: HashSet<u64>,
}

/// Seconds unencrypted frames stay acceptable after a downgrade (the spec keeps old keys 10 s).
const PASSTHROUGH_WINDOW: u32 = 10;

fn trace(msg: &str) {
    if model::trace::enabled() {
        eprintln!("[dave] {msg}");
    }
}

impl Dave {
    pub fn new(user_id: u64, channel_id: u64) -> Self {
        Self {
            user_id,
            channel_id,
            session: None,
            version: 0,
            members: HashSet::from([user_id]),
        }
    }

    pub fn version(&self) -> u16 {
        self.version
    }

    /// True once our frames are end-to-end encrypted (DAVE negotiated *and* the MLS group is in place).
    /// Found live: negotiation alone (dave=1) happens long before the group exists.
    pub fn is_e2ee(&self) -> bool {
        self.version > 0 && self.session.as_ref().is_some_and(DaveSession::can_encrypt)
    }

    /// The call's voice privacy code (shown to the user to compare), once the group is established.
    pub fn privacy_code(&self) -> Option<String> {
        self.session.as_ref()?.voice_privacy_code().map(str::to_owned)
    }

    /// React to one voice gateway message; the result is what to send back, in order.
    pub fn handle(&mut self, m: &Incoming) -> Vec<Out> {
        match m {
            Incoming::SessionDescription { dave_protocol_version, .. } => {
                self.version = *dave_protocol_version;
                if self.version > 0 { self.restart() } else { self.passthrough(); vec![] }
            }
            Incoming::ClientsConnect(ids) => {
                self.members.extend(ids);
                vec![]
            }
            Incoming::ClientDisconnect(id) => {
                if *id != self.user_id {
                    self.members.remove(id);
                }
                vec![]
            }
            Incoming::PrepareEpoch { epoch, protocol_version } => {
                self.version = *protocol_version;
                if *epoch == 1 { self.restart() } else { vec![] }
            }
            Incoming::ExternalSender(data) => {
                if let Some(s) = &mut self.session {
                    let _ = s.set_external_sender(data);
                }
                vec![]
            }
            Incoming::Proposals { operation_type, data } => {
                let op = if *operation_type == 0 {
                    ProposalsOperationType::APPEND
                } else {
                    ProposalsOperationType::REVOKE
                };
                let members = self.member_list();
                let Some(s) = &mut self.session else { return vec![] };
                match s.process_proposals(op, data, Some(&members)) {
                    Ok(Some(cw)) => vec![Out::Binary(proto::commit_welcome(&cw.commit, cw.welcome.as_deref()))],
                    Ok(None) => vec![],
                    Err(e) => {
                        trace(&format!("proposals rejected: {e:?}"));
                        vec![]
                    }
                }
            }
            Incoming::AnnounceCommit { transition_id, commit } => {
                let ok = self.session.as_mut().map(|s| s.process_commit(commit));
                match ok {
                    Some(Ok(true)) => self.stage(*transition_id),
                    Some(Ok(false)) | None => vec![], // not for our group state: ignored, per davey
                    Some(Err(e)) => {
                        trace(&format!("commit rejected: {e:?}"));
                        self.invalid(*transition_id)
                    }
                }
            }
            Incoming::Welcome { transition_id, welcome } => {
                let members = self.member_list();
                let ok = self.session.as_mut().map(|s| s.process_welcome(welcome, Some(&members)));
                match ok {
                    Some(Ok(())) => self.stage(*transition_id),
                    Some(Err(e)) => {
                        trace(&format!("welcome rejected: {e:?}"));
                        self.invalid(*transition_id)
                    }
                    None => vec![],
                }
            }
            Incoming::PrepareTransition { transition_id, protocol_version } => {
                if *protocol_version == 0 {
                    self.passthrough();
                }
                if let Some(s) = &mut self.session {
                    let _ = s.prepare_transition(*transition_id, *protocol_version);
                }
                self.version = *protocol_version;
                Self::ready(*transition_id)
            }
            Incoming::ExecuteTransition { transition_id } => {
                if let Some(s) = &mut self.session {
                    let _ = s.execute_transition(*transition_id);
                }
                vec![]
            }
            _ => vec![],
        }
    }

    /// Encrypt one Opus frame for sending (unchanged in a transport-only call).
    pub fn encrypt(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        if self.version == 0 {
            return Some(frame.to_vec());
        }
        let s = self.session.as_mut()?;
        s.encrypt_opus(frame).ok().map(|c| c.into_owned())
    }

    /// Decrypt one received Opus frame from `user_id`. `None` = drop it (no key yet, or forged).
    pub fn decrypt(&mut self, user_id: u64, frame: &[u8]) -> Option<Vec<u8>> {
        match &mut self.session {
            Some(s) => match s.decrypt(user_id, MediaType::AUDIO, frame) {
                Ok(f) => Some(f),
                // In passthrough (downgrade, or before keys arrive) unencrypted frames are allowed.
                Err(_) if s.can_passthrough(user_id) => Some(frame.to_vec()),
                Err(_) => None,
            },
            None if self.version == 0 => Some(frame.to_vec()),
            None => None,
        }
    }

    fn member_list(&self) -> Vec<u64> {
        self.members.iter().copied().collect()
    }

    /// New (or first) group for this call: fresh session state and a key package.
    fn restart(&mut self) -> Vec<Out> {
        let Some(v) = NonZeroU16::new(self.version) else { return vec![] };
        let s = match self.session.take() {
            Some(mut s) => s
                .reinit(v, self.user_id, self.channel_id, None)
                .map(|_| s)
                .ok(),
            None => DaveSession::new(v, self.user_id, self.channel_id, None).ok(),
        };
        self.session = s;
        self.key_package()
    }

    fn key_package(&mut self) -> Vec<Out> {
        match self.session.as_mut().map(DaveSession::create_key_package) {
            Some(Ok(kp)) => vec![Out::Binary(proto::key_package(&kp))],
            _ => vec![],
        }
    }

    /// A processed commit/welcome: stage the new keys for this transition and say we are ready.
    fn stage(&mut self, transition_id: u16) -> Vec<Out> {
        if let Some(s) = &mut self.session {
            let _ = s.prepare_transition(transition_id, self.version);
        }
        Self::ready(transition_id)
    }

    fn ready(transition_id: u16) -> Vec<Out> {
        // Transition id 0 is applied at once and needs no reply.
        if transition_id == 0 {
            vec![]
        } else {
            vec![Out::Text(proto::transition_ready(transition_id))]
        }
    }

    /// Report a commit/welcome we could not process and start over (the gateway re-adds us).
    fn invalid(&mut self, transition_id: u16) -> Vec<Out> {
        let mut out = vec![Out::Text(proto::invalid_commit_welcome(transition_id))];
        out.extend(self.restart());
        out
    }

    fn passthrough(&mut self) {
        if let Some(s) = &mut self.session {
            s.set_passthrough_mode(true, Some(PASSTHROUGH_WINDOW));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(v: u16) -> Incoming {
        Incoming::SessionDescription {
            mode: proto::AES_MODE.into(),
            secret_key: [0; 32],
            dave_protocol_version: v,
            video_codec: None,
        }
    }

    fn is_key_package(o: &Out) -> bool {
        matches!(o, Out::Binary(b) if b.len() > 50 && b[0] == proto::op::DAVE_KEY_PACKAGE)
    }

    #[test]
    fn session_start_sends_a_key_package() {
        let mut d = Dave::new(300, 200);
        let out = d.handle(&desc(1));
        assert_eq!(out.len(), 1);
        assert!(is_key_package(&out[0]), "{out:?}");
        assert_eq!(d.version(), 1);
        // Not yet in a group: nothing can be encrypted, and unknown senders are dropped.
        assert_eq!(d.encrypt(b"frame"), None);
        assert_eq!(d.decrypt(9, b"frame"), None);
    }

    #[test]
    fn transport_only_call_passes_frames_through() {
        let mut d = Dave::new(300, 200);
        assert!(d.handle(&desc(0)).is_empty());
        assert_eq!(d.encrypt(b"frame").as_deref(), Some(&b"frame"[..]));
        assert_eq!(d.decrypt(9, b"frame").as_deref(), Some(&b"frame"[..]));
    }

    #[test]
    fn new_epoch_restarts_and_transitions_are_acknowledged() {
        let mut d = Dave::new(300, 200);
        d.handle(&desc(1));
        let out = d.handle(&Incoming::PrepareEpoch { epoch: 1, protocol_version: 1 });
        assert!(out.len() == 1 && is_key_package(&out[0]), "epoch 1 = new group: {out:?}");
        assert!(d.handle(&Incoming::PrepareEpoch { epoch: 5, protocol_version: 1 }).is_empty());

        // Downgrade announced: we say ready (transition 7) and accept unencrypted frames.
        let out = d.handle(&Incoming::PrepareTransition { transition_id: 7, protocol_version: 0 });
        assert_eq!(out, vec![Out::Text(proto::transition_ready(7))]);
        assert_eq!(d.version(), 0);
        assert_eq!(d.encrypt(b"x").as_deref(), Some(&b"x"[..]));
        // Transition 0 applies at once: no reply.
        assert!(d.handle(&Incoming::PrepareTransition { transition_id: 0, protocol_version: 0 }).is_empty());
    }

    #[test]
    fn garbage_commit_or_welcome_is_reported_and_restarts() {
        let mut d = Dave::new(300, 200);
        d.handle(&desc(1));
        let out = d.handle(&Incoming::Welcome { transition_id: 4, welcome: vec![1, 2, 3] });
        assert_eq!(out[0], Out::Text(proto::invalid_commit_welcome(4)));
        assert!(out.len() == 2 && is_key_package(&out[1]), "{out:?}");
    }

    #[test]
    fn membership_tracks_connect_and_disconnect() {
        let mut d = Dave::new(300, 200);
        d.handle(&Incoming::ClientsConnect(vec![1, 2]));
        d.handle(&Incoming::ClientDisconnect(1));
        d.handle(&Incoming::ClientDisconnect(300)); // never drop ourselves
        let mut m = d.member_list();
        m.sort_unstable();
        assert_eq!(m, [2, 300]);
    }
}
