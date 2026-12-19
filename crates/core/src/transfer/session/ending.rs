use super::super::{CancelReason, Failure, TransferSide, TransferState};

#[derive(Debug)]
pub(in crate::transfer) enum SessionError {
    Local(Failure),
    Peer(CancelReason),
}

impl From<Failure> for SessionError {
    fn from(failure: Failure) -> Self {
        Self::Local(failure)
    }
}

impl SessionError {
    pub(in crate::transfer) fn into_state(self, peer: TransferSide) -> TransferState {
        match self {
            Self::Peer(reason @ (CancelReason::User | CancelReason::Shutdown)) => {
                TransferState::Cancelled { by: peer, reason }
            }
            Self::Peer(CancelReason::Storage) => TransferState::Failed(Failure::PeerStorage),
            Self::Peer(CancelReason::Protocol) => TransferState::Failed(Failure::Protocol),
            Self::Local(failure) => TransferState::Failed(failure),
        }
    }
}
