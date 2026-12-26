use local_first_core::discovery::DeviceInfo;
use local_first_core::identity::format_name;
use local_first_core::transfer::{
    CancelReason, Failure, ItemKind, Offer, RejectReason, TransferEvent, TransferSide,
    TransferState,
};
use serde::{Serialize, Serializer};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use super::send::MAX_TEXT_BYTES;

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn serialize_bytes<S: Serializer>(
    n: &impl std::fmt::Display,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(n)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OfferedFile {
    pub(crate) index: u32,
    pub(crate) name: String,
    #[serde(serialize_with = "serialize_bytes")]
    pub(crate) size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingOffer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) files: Option<Vec<OfferedFile>>,
    pub(crate) expires_at: u64,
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
            TransferState::Sending { .. } => Self::Sending,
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

    pub(super) fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Rejected { .. } | Self::Cancelled { .. } | Self::Failed { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum TransferContent {
    Files {
        file_count: u32,
        first_file_name: String,
        accepted_count: Option<u32>,
    },
    Text,
}

impl TransferContent {
    pub(super) fn files(count: usize, first_name: &str) -> Self {
        Self::Files {
            file_count: u32::try_from(count).unwrap_or(u32::MAX),
            first_file_name: first_name.to_owned(),
            accepted_count: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TransferRecord {
    pub(crate) transfer_id: Uuid,
    pub(crate) direction: Direction,
    pub(crate) peer: DeviceInfo,
    #[serde(flatten)]
    pub(crate) content: TransferContent,
    #[serde(serialize_with = "serialize_bytes")]
    pub(crate) transferred_bytes: u128,
    #[serde(serialize_with = "serialize_bytes")]
    pub(crate) total_bytes: u128,
    pub(crate) state: RecordState,
    pub(crate) started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ended_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pending: Option<PendingOffer>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) had_later_send: bool,
}

impl TransferRecord {
    pub(crate) fn incoming(peer_id: &str, offer: &Offer, started_at: u64) -> Option<Self> {
        let (first, rest) = offer.items.split_first()?;
        let (content, total_bytes, files) = match &first.kind {
            ItemKind::Text => {
                if !rest.is_empty() || !(1..=MAX_TEXT_BYTES as u64).contains(&first.size) {
                    return None;
                }
                (TransferContent::Text, u128::from(first.size), None)
            }
            ItemKind::File { name } => {
                let mut files = Vec::with_capacity(offer.items.len());
                let mut total = 0u128;
                for item in &offer.items {
                    let ItemKind::File { name } = &item.kind else {
                        return None;
                    };
                    files.push(OfferedFile {
                        index: item.index,
                        name: name.clone(),
                        size: item.size,
                    });
                    total += u128::from(item.size);
                }
                (
                    TransferContent::files(files.len(), name),
                    total,
                    Some(files),
                )
            }
        };
        Some(Self {
            transfer_id: offer.transfer_id,
            direction: Direction::Receive,
            peer: DeviceInfo {
                device_id: peer_id.to_owned(),
                display_name: format_name(offer.sender_platform, peer_id),
                platform: offer.sender_platform,
            },
            content,
            transferred_bytes: 0,
            total_bytes,
            state: RecordState::Waiting,
            started_at,
            ended_at: None,
            pending: Some(PendingOffer {
                files,
                expires_at: started_at.saturating_add(60_000),
            }),
            had_later_send: false,
        })
    }

    pub(super) fn can_retry(&self) -> bool {
        self.direction == Direction::Send
            && matches!(self.content, TransferContent::Files { .. })
            && match &self.state {
                RecordState::Rejected { reason } => *reason != RejectReason::Invalid,
                RecordState::Failed { .. } | RecordState::Cancelled { .. } => true,
                RecordState::Connecting
                | RecordState::Waiting
                | RecordState::Sending
                | RecordState::Receiving
                | RecordState::Completed => false,
            }
    }

    pub(super) fn can_cancel(&self) -> bool {
        matches!(
            (self.direction, &self.state),
            (
                Direction::Send,
                RecordState::Connecting | RecordState::Waiting | RecordState::Sending
            ) | (Direction::Receive, RecordState::Receiving)
        )
    }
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
                let approved = match &state {
                    TransferState::Sending {
                        accepted_indices,
                        total_bytes,
                    } => Some((
                        u32::try_from(accepted_indices.len()).unwrap_or(u32::MAX),
                        *total_bytes,
                    )),
                    _ => None,
                };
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
                if let Some((count, total_bytes)) = approved {
                    if let TransferContent::Files { accepted_count, .. } = &mut record.content {
                        *accepted_count = Some(count);
                    }
                    record.total_bytes = total_bytes;
                }
                if matches!(next, RecordState::Completed) {
                    record.transferred_bytes = record.total_bytes;
                }
                if !matches!(next, RecordState::Waiting) {
                    record.pending = None;
                }
                if next.is_terminal() {
                    record.ended_at = Some(unix_millis());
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
    use super::{
        CancelBy, Direction, FailReason, RecordState, TransferContent, TransferSnapshot, Update,
    };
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
            content: TransferContent::files(1, "样本.bin"),
            transferred_bytes: 0,
            total_bytes: 100,
            state: RecordState::Connecting,
            started_at: 1,
            ended_at: None,
            pending: None,
            had_later_send: false,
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
            mapped(
                Direction::Send,
                TransferState::Sending {
                    accepted_indices: vec![0],
                    total_bytes: 100,
                },
            ),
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
            s.apply(state(TransferState::Sending {
                accepted_indices: vec![0],
                total_bytes: 100,
            })),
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
    fn zero_only_approved() {
        let id = Uuid::from_u128(1);
        let mut s = sending_snapshot();
        s.records[0].content = TransferContent::files(2, "样本.bin");
        s.changed();
        let state = |state| TransferEvent::State {
            transfer_id: id,
            state,
        };
        s.apply(state(TransferState::Sending {
            accepted_indices: vec![1],
            total_bytes: 0,
        }))
        .unwrap();
        s.apply(state(TransferState::Completed)).unwrap();
        let r = &s.records[0];
        assert!(matches!(
            r.content,
            TransferContent::Files {
                accepted_count: Some(1),
                ..
            }
        ));
        assert_eq!((r.total_bytes, r.transferred_bytes), (0, 0));
    }

    #[test]
    fn terminal_time_once() {
        let id = Uuid::from_u128(1);
        for state in [
            TransferState::Completed,
            TransferState::Rejected(RejectReason::Declined),
            TransferState::Failed(Failure::Protocol),
            TransferState::Cancelled {
                by: TransferSide::Sender,
                reason: CancelReason::User,
            },
        ] {
            let mut s = sending_snapshot();
            assert!(json!(s)["records"][0].get("endedAt").is_none());
            let update = s
                .apply(TransferEvent::State {
                    transfer_id: id,
                    state,
                })
                .unwrap();
            let ended = json!(update)["records"][0]["endedAt"].as_u64().unwrap();
            assert!(ended > 1);
            assert!(
                s.apply(TransferEvent::State {
                    transfer_id: id,
                    state: TransferState::Waiting
                })
                .is_none()
            );
            assert_eq!(json!(s.changed())["records"][0]["endedAt"], ended);
        }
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

    fn verified_offer() -> (String, local_first_core::transfer::Offer) {
        let peer_id = format!("K7QD{}", "A".repeat(48));
        let offer = local_first_core::transfer::Offer {
            transfer_id: Uuid::from_u128(9),
            sender_name: "冒名".into(),
            sender_platform: Platform::Windows,
            items: vec![
                local_first_core::transfer::Item {
                    index: 7,
                    size: u64::MAX,
                    kind: local_first_core::transfer::ItemKind::File {
                        name: "甲.bin".into(),
                    },
                },
                local_first_core::transfer::Item {
                    index: 2,
                    size: 1,
                    kind: local_first_core::transfer::ItemKind::File { name: "乙".into() },
                },
            ],
        };
        (peer_id, offer)
    }

    #[test]
    fn verified_offer_record() {
        let (peer_id, offer) = verified_offer();
        let r = super::TransferRecord::incoming(&peer_id, &offer, 1_000).unwrap();
        let j = serde_json::json!(r);
        assert_eq!(j["kind"], "files");
        assert_eq!(j["fileCount"], 2);
        assert_eq!(j["firstFileName"], "甲.bin");
        assert_eq!(j.get("acceptedCount"), Some(&json!(null)));
        assert_eq!(j["peer"]["displayName"], "Windows · K7QD");
        assert_eq!(j["peer"]["deviceId"], peer_id);
        assert_eq!(j["totalBytes"], "18446744073709551616");
        assert_eq!(
            j["pending"],
            serde_json::json!({"expiresAt":61000,"files":[
                {"index":7,"name":"甲.bin","size":"18446744073709551615"},
                {"index":2,"name":"乙","size":"1"}
            ]})
        );
        assert!(!j.to_string().contains("冒名"));
    }

    #[test]
    fn text_offer() {
        let (peer_id, mut offer) = verified_offer();
        offer.items.truncate(1);
        let item = &mut offer.items[0];
        item.kind = local_first_core::transfer::ItemKind::Text;
        item.size = 3;
        let r = super::TransferRecord::incoming(&peer_id, &offer, 1_000).unwrap();
        let j = json!(r);
        assert_eq!(j["kind"], "text");
        assert_eq!(j["peer"]["deviceId"], peer_id);
        assert_eq!(j["peer"]["displayName"], "Windows · K7QD");
        assert_eq!(j["totalBytes"], "3");
        assert_eq!(j["pending"], json!({"expiresAt": 61000}));
        for key in ["firstFileName", "fileCount", "acceptedCount"] {
            assert!(j.get(key).is_none());
        }
        for (size, valid) in [(0, false), (1, true), (1_048_576, true), (1_048_577, false)] {
            offer.items[0].size = size;
            assert_eq!(
                super::TransferRecord::incoming(&peer_id, &offer, 0).is_some(),
                valid
            );
        }
    }

    #[test]
    fn cancel_scope() {
        let states = [
            RecordState::Connecting,
            RecordState::Waiting,
            RecordState::Sending,
            RecordState::Receiving,
            RecordState::Completed,
            RecordState::Rejected {
                reason: RejectReason::Declined,
            },
            RecordState::Cancelled {
                by: CancelBy::Local,
                reason: CancelReason::User,
            },
            RecordState::Failed {
                reason: FailReason::Io,
            },
        ];
        for direction in [Direction::Send, Direction::Receive] {
            for state in &states {
                let mut record = sending_snapshot().records.remove(0);
                record.direction = direction;
                record.state = state.clone();
                let allowed = matches!(
                    (direction, state),
                    (
                        Direction::Send,
                        RecordState::Connecting | RecordState::Waiting | RecordState::Sending
                    ) | (Direction::Receive, RecordState::Receiving)
                );
                assert_eq!(record.can_cancel(), allowed);
            }
        }
        let mut s = sending_snapshot();
        s.records[0].state = RecordState::Sending;
        s.records[0].transferred_bytes = 100;
        s.records[0].total_bytes = 100;
        assert!(s.records[0].can_cancel());
        let cancelled = TransferEvent::State {
            transfer_id: Uuid::from_u128(1),
            state: TransferState::Cancelled {
                by: TransferSide::Sender,
                reason: CancelReason::User,
            },
        };
        assert!(matches!(s.apply(cancelled), Some(Update::Changed(_))));
        let ended = s.clone();
        assert!(!s.records[0].can_cancel());
        let late_completed = TransferEvent::State {
            transfer_id: Uuid::from_u128(1),
            state: TransferState::Completed,
        };
        let late_progress = TransferEvent::Progress {
            transfer_id: Uuid::from_u128(1),
            transferred_bytes: 100,
            total_bytes: 100,
        };
        assert!(s.apply(late_completed).is_none() && s.apply(late_progress).is_none());
        assert_eq!(s, ended);
    }

    #[test]
    fn rejects_mixed_or_empty_offer() {
        let (peer_id, mut offer) = verified_offer();
        offer.items[1].kind = local_first_core::transfer::ItemKind::Text;
        assert!(super::TransferRecord::incoming(&peer_id, &offer, 0).is_none());
        offer.items[0].kind = local_first_core::transfer::ItemKind::Text;
        offer.items[0].size = 3;
        assert!(super::TransferRecord::incoming(&peer_id, &offer, 0).is_none());
        offer.items.clear();
        assert!(super::TransferRecord::incoming(&peer_id, &offer, 0).is_none());
    }

    #[test]
    fn clears_pending() {
        let (peer_id, offer) = verified_offer();
        let incoming = super::TransferRecord::incoming(&peer_id, &offer, 1_000).unwrap();
        for state in [
            TransferState::Receiving,
            TransferState::Rejected(RejectReason::Timeout),
            TransferState::Failed(Failure::Io(std::io::Error::other("io"))),
            TransferState::Cancelled {
                by: TransferSide::Sender,
                reason: CancelReason::User,
            },
        ] {
            let mut snapshot = TransferSnapshot::default();
            snapshot.records.push(incoming.clone());
            snapshot
                .apply(TransferEvent::State {
                    transfer_id: incoming.transfer_id,
                    state,
                })
                .unwrap();
            assert!(json!(snapshot.records[0]).get("pending").is_none());
            assert_eq!(
                json!(snapshot.records[0])["endedAt"].is_u64(),
                snapshot.records[0].state.is_terminal()
            );
        }
        assert!(
            json!(sending_snapshot().records[0])
                .get("pending")
                .is_none()
        );
    }

    #[test]
    fn retry_scope() {
        let mut record = sending_snapshot().records.remove(0);
        let cases = [
            (
                RecordState::Rejected {
                    reason: RejectReason::Declined,
                },
                true,
            ),
            (
                RecordState::Rejected {
                    reason: RejectReason::Timeout,
                },
                true,
            ),
            (
                RecordState::Rejected {
                    reason: RejectReason::Busy,
                },
                true,
            ),
            (
                RecordState::Rejected {
                    reason: RejectReason::Invalid,
                },
                false,
            ),
            (
                RecordState::Cancelled {
                    by: CancelBy::Local,
                    reason: CancelReason::User,
                },
                true,
            ),
            (
                RecordState::Cancelled {
                    by: CancelBy::Peer,
                    reason: CancelReason::User,
                },
                true,
            ),
            (
                RecordState::Cancelled {
                    by: CancelBy::Peer,
                    reason: CancelReason::Shutdown,
                },
                true,
            ),
            (
                RecordState::Failed {
                    reason: FailReason::Connect,
                },
                true,
            ),
            (
                RecordState::Failed {
                    reason: FailReason::Storage,
                },
                true,
            ),
            (
                RecordState::Failed {
                    reason: FailReason::PeerStorage,
                },
                true,
            ),
            (
                RecordState::Failed {
                    reason: FailReason::Io,
                },
                true,
            ),
            (
                RecordState::Failed {
                    reason: FailReason::Protocol,
                },
                true,
            ),
            (
                RecordState::Failed {
                    reason: FailReason::DecisionTimeout,
                },
                true,
            ),
            (
                RecordState::Failed {
                    reason: FailReason::DecisionDropped,
                },
                true,
            ),
            (
                RecordState::Failed {
                    reason: FailReason::Unknown,
                },
                true,
            ),
            (RecordState::Connecting, false),
            (RecordState::Waiting, false),
            (RecordState::Sending, false),
            (RecordState::Receiving, false),
            (RecordState::Completed, false),
        ];
        for (state, allowed) in cases {
            record.state = state;
            record.direction = Direction::Send;
            assert_eq!(record.can_retry(), allowed);
            record.direction = Direction::Receive;
            assert!(!record.can_retry());
        }
    }
}
