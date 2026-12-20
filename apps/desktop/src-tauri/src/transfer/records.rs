use local_first_core::discovery::DeviceInfo;
use local_first_core::transfer::{
    CancelReason, Failure, RejectReason, TransferEvent, TransferSide, TransferState,
};
use serde::{Serialize, Serializer};
use uuid::Uuid;

fn serialize_bytes<S: Serializer>(n: &u128, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(n)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Direction {
    Send,
    Receive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CancelBy {
    Local,
    Peer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FailReason {
    Connect,
    Storage,
    PeerStorage,
    Io,
    Protocol,
    DecisionTimeout,
    DecisionDropped,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum RecordState {
    Connecting,
    Waiting,
    Sending,
    Receiving,
    Completed,
    Rejected { reason: RejectReason },
    Cancelled { by: CancelBy, reason: CancelReason },
    Failed { reason: FailReason },
}

impl RecordState {
    pub(crate) fn from_core(direction: Direction, state: TransferState) -> Self {
        match state {
            TransferState::Connecting => Self::Connecting,
            TransferState::Waiting => Self::Waiting,
            TransferState::Sending => Self::Sending,
            TransferState::Receiving => Self::Receiving,
            TransferState::Completed => Self::Completed,
            TransferState::Rejected(reason) => Self::Rejected { reason },
            TransferState::Cancelled { by, reason } => Self::Cancelled {
                by: if matches!(
                    (direction, by),
                    (Direction::Send, TransferSide::Sender)
                        | (Direction::Receive, TransferSide::Receiver)
                ) {
                    CancelBy::Local
                } else {
                    CancelBy::Peer
                },
                reason,
            },
            TransferState::Failed(failure) => Self::Failed {
                reason: match failure {
                    Failure::Connect(_) => FailReason::Connect,
                    Failure::Storage(_) => FailReason::Storage,
                    Failure::PeerStorage => FailReason::PeerStorage,
                    Failure::Io(_) => FailReason::Io,
                    Failure::Protocol => FailReason::Protocol,
                    Failure::DecisionTimeout => FailReason::DecisionTimeout,
                    Failure::DecisionDropped => FailReason::DecisionDropped,
                    _ => FailReason::Unknown,
                },
            },
            _ => Self::Failed {
                reason: FailReason::Unknown,
            },
        }
    }

    fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Rejected { .. } | Self::Cancelled { .. } | Self::Failed { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TransferRecord {
    pub(crate) transfer_id: Uuid,
    pub(crate) direction: Direction,
    pub(crate) peer: DeviceInfo,
    pub(crate) file_count: u32,
    pub(crate) first_file_name: String,
    pub(crate) accepted_count: Option<u32>,
    #[serde(serialize_with = "serialize_bytes")]
    pub(crate) transferred_bytes: u128,
    #[serde(serialize_with = "serialize_bytes")]
    pub(crate) total_bytes: u128,
    pub(crate) state: RecordState,
    pub(crate) started_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TransferSnapshot {
    pub(crate) sequence: u64,
    pub(crate) records: Vec<TransferRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TransferProgress {
    transfer_id: Uuid,
    #[serde(serialize_with = "serialize_bytes")]
    transferred_bytes: u128,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum Update {
    Changed(TransferSnapshot),
    Progress(TransferProgress),
}

impl Update {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Changed(_) => "transfers-changed",
            Self::Progress(_) => "transfer-progress",
        }
    }
}

impl TransferSnapshot {
    pub(crate) fn changed(&mut self) -> Update {
        self.sequence += 1;
        Update::Changed(self.clone())
    }

    pub(crate) fn apply(&mut self, event: TransferEvent) -> Option<Update> {
        match event {
            TransferEvent::State { transfer_id, state } => {
                let record = self
                    .records
                    .iter_mut()
                    .find(|record| record.transfer_id == transfer_id)?;
                if record.state.is_terminal() {
                    return None;
                }
                let next = RecordState::from_core(record.direction, state);
                if record.state == next {
                    return None;
                }
                if matches!(next, RecordState::Completed) {
                    record.transferred_bytes = record.total_bytes;
                }
                record.state = next;
                Some(self.changed())
            }
            TransferEvent::Progress {
                transfer_id,
                transferred_bytes,
                total_bytes,
            } => {
                let record = self
                    .records
                    .iter_mut()
                    .find(|record| record.transfer_id == transfer_id)?;
                if record.state.is_terminal() || transferred_bytes <= record.transferred_bytes {
                    return None;
                }
                record.transferred_bytes = transferred_bytes;
                record.total_bytes = total_bytes;
                Some(Update::Progress(TransferProgress {
                    transfer_id,
                    transferred_bytes,
                }))
            }
            TransferEvent::Incoming(_) | _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Direction, RecordState, TransferSnapshot, Update};
    use local_first_core::discovery::DeviceInfo;
    use local_first_core::identity::Platform;
    use local_first_core::transfer::{
        CancelReason, Failure, RejectReason, TransferEvent, TransferSide, TransferState,
    };
    use serde_json::json;
    use uuid::Uuid;

    fn peer() -> DeviceInfo {
        DeviceInfo {
            device_id: "A".repeat(52),
            display_name: "Windows · AAAA".into(),
            platform: Platform::Windows,
        }
    }

    fn sending_snapshot() -> TransferSnapshot {
        let mut snapshot = TransferSnapshot::default();
        snapshot.records.push(super::TransferRecord {
            transfer_id: Uuid::from_u128(1),
            direction: Direction::Send,
            peer: peer(),
            file_count: 1,
            first_file_name: "样本.bin".into(),
            accepted_count: None,
            transferred_bytes: 0,
            total_bytes: 100,
            state: RecordState::Connecting,
            started_at: 1,
        });
        snapshot
    }

    #[test]
    fn states_and_reasons() {
        let mapped = |direction, state| json!(RecordState::from_core(direction, state));
        assert_eq!(
            mapped(Direction::Send, TransferState::Connecting),
            json!({"kind":"connecting"})
        );
        assert_eq!(
            mapped(Direction::Send, TransferState::Waiting),
            json!({"kind":"waiting"})
        );
        assert_eq!(
            mapped(Direction::Send, TransferState::Sending),
            json!({"kind":"sending"})
        );
        assert_eq!(
            mapped(Direction::Receive, TransferState::Receiving),
            json!({"kind":"receiving"})
        );
        assert_eq!(
            mapped(Direction::Send, TransferState::Completed),
            json!({"kind":"completed"})
        );
        assert_eq!(
            mapped(
                Direction::Send,
                TransferState::Rejected(RejectReason::Declined)
            ),
            json!({"kind":"rejected","reason":"declined"})
        );
        assert_eq!(
            mapped(Direction::Send, TransferState::Rejected(RejectReason::Busy)),
            json!({"kind":"rejected","reason":"busy"})
        );
        assert_eq!(
            mapped(
                Direction::Send,
                TransferState::Rejected(RejectReason::Timeout)
            ),
            json!({"kind":"rejected","reason":"timeout"})
        );
        assert_eq!(
            mapped(
                Direction::Send,
                TransferState::Rejected(RejectReason::Invalid)
            ),
            json!({"kind":"rejected","reason":"invalid"})
        );
        assert_eq!(
            mapped(
                Direction::Receive,
                TransferState::Cancelled {
                    by: TransferSide::Sender,
                    reason: CancelReason::Shutdown
                }
            ),
            json!({"kind":"cancelled","by":"peer","reason":"shutdown"})
        );
        assert_eq!(
            mapped(
                Direction::Send,
                TransferState::Cancelled {
                    by: TransferSide::Sender,
                    reason: CancelReason::User
                }
            ),
            json!({"kind":"cancelled","by":"local","reason":"user"})
        );
        assert_eq!(
            mapped(
                Direction::Send,
                TransferState::Failed(Failure::DecisionTimeout)
            ),
            json!({"kind":"failed","reason":"decisionTimeout"})
        );
        assert_eq!(
            mapped(
                Direction::Send,
                TransferState::Failed(Failure::Connect(
                    local_first_core::transfer::ConnectError::Timeout
                ))
            ),
            json!({"kind":"failed","reason":"connect"})
        );
        assert_eq!(
            mapped(
                Direction::Receive,
                TransferState::Failed(Failure::Storage(std::io::Error::other("C:\\secret")))
            ),
            json!({"kind":"failed","reason":"storage"})
        );
        assert_eq!(
            mapped(Direction::Send, TransferState::Failed(Failure::PeerStorage)),
            json!({"kind":"failed","reason":"peerStorage"})
        );
        assert_eq!(
            mapped(
                Direction::Send,
                TransferState::Failed(Failure::Io(std::io::Error::other("io")))
            ),
            json!({"kind":"failed","reason":"io"})
        );
        assert_eq!(
            mapped(Direction::Send, TransferState::Failed(Failure::Protocol)),
            json!({"kind":"failed","reason":"protocol"})
        );
        assert_eq!(
            mapped(
                Direction::Receive,
                TransferState::Failed(Failure::DecisionDropped)
            ),
            json!({"kind":"failed","reason":"decisionDropped"})
        );
    }

    #[test]
    fn monotonic_updates() {
        let id = Uuid::from_u128(1);
        let mut s = sending_snapshot();
        let state = |state| TransferEvent::State {
            transfer_id: id,
            state,
        };
        let progress = |transferred_bytes| TransferEvent::Progress {
            transfer_id: id,
            transferred_bytes,
            total_bytes: 100,
        };
        let added = s.changed();
        assert_eq!(added.name(), "transfers-changed");
        assert_eq!(json!(added), json!(s));
        assert_eq!(json!(added)["records"][0]["firstFileName"], "样本.bin");
        assert_eq!(json!(added)["records"][0]["totalBytes"], "100");
        assert_eq!(s.sequence, 1);
        assert!(s.apply(state(TransferState::Connecting)).is_none());
        assert!(matches!(
            s.apply(state(TransferState::Waiting)),
            Some(Update::Changed(_))
        ));
        assert!(matches!(
            s.apply(state(TransferState::Sending)),
            Some(Update::Changed(_))
        ));
        let p = s.apply(progress(42)).unwrap();
        assert_eq!(p.name(), "transfer-progress");
        assert_eq!(json!(p), json!({"transferId":id,"transferredBytes":"42"}));
        assert!(s.apply(progress(41)).is_none() && s.apply(progress(42)).is_none());
        assert_eq!((s.sequence, s.records[0].transferred_bytes), (3, 42));
        assert!(matches!(
            s.apply(state(TransferState::Completed)),
            Some(Update::Changed(_))
        ));
        assert_eq!((s.sequence, s.records[0].transferred_bytes), (4, 100));
        assert!(s.apply(progress(90)).is_none());
        assert!(s.apply(state(TransferState::Waiting)).is_none());
    }

    #[test]
    fn unknown_and_removal() {
        let mut s = sending_snapshot();
        s.changed();
        assert_eq!(s.sequence, 1);
        let unknown = Uuid::from_u128(2);
        assert!(
            s.apply(TransferEvent::State {
                transfer_id: unknown,
                state: TransferState::Waiting
            })
            .is_none()
        );
        assert!(
            s.apply(TransferEvent::Progress {
                transfer_id: unknown,
                transferred_bytes: 1,
                total_bytes: 100
            })
            .is_none()
        );
        s.records.clear();
        s.changed();
        assert_eq!(json!(s), json!({"sequence":2,"records":[]}));
    }

    #[test]
    fn large_progress() {
        let id = Uuid::from_u128(1);
        let mut s = sending_snapshot();
        s.records[0].total_bytes = 1u128 << 64;
        s.records[0].state = RecordState::Sending;
        s.changed();
        let p = s
            .apply(TransferEvent::Progress {
                transfer_id: id,
                transferred_bytes: 1u128 << 64,
                total_bytes: 1u128 << 64,
            })
            .unwrap();
        assert_eq!(json!(p)["transferredBytes"], "18446744073709551616");
    }
}
