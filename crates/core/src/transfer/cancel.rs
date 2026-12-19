use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

type Ack = oneshot::Sender<()>;
type Requests = HashMap<Uuid, Option<oneshot::Sender<Ack>>>;

#[derive(Clone)]
pub(super) struct Active(Arc<Registry>);

struct Registry {
    requests: Mutex<Requests>,
    stopping: watch::Sender<bool>,
}

impl Active {
    pub(super) fn new() -> Self {
        Self(Arc::new(Registry {
            requests: Mutex::new(HashMap::new()),
            stopping: watch::Sender::new(false),
        }))
    }

    pub(super) fn stop(&self) {
        self.0.stopping.send_replace(true);
    }

    pub(super) fn is_stopped(&self) -> bool {
        *self.0.stopping.borrow()
    }

    pub(super) async fn stopped(&self) {
        let _ = self
            .0
            .stopping
            .subscribe()
            .wait_for(|stopped| *stopped)
            .await;
    }

    pub(super) fn register(&self, id: Uuid) -> Option<Lease> {
        let mut requests = self.0.requests.lock().unwrap();
        if self.is_stopped() {
            return None;
        }
        let Entry::Vacant(entry) = requests.entry(id) else {
            return None;
        };
        let (send, receive) = oneshot::channel();
        entry.insert(Some(send));
        Some(Lease {
            active: self.clone(),
            id,
            receive,
        })
    }

    pub(super) async fn cancel(&self, id: Uuid) -> bool {
        // 取出请求通道后仍保留 ID，直到原会话释放登记。
        let request = self
            .0
            .requests
            .lock()
            .unwrap()
            .get_mut(&id)
            .and_then(Option::take);
        let Some(request) = request else {
            return false;
        };
        let (ack, received) = oneshot::channel();
        request.send(ack).is_ok() && received.await.is_ok()
    }
}

pub(super) struct Lease {
    active: Active,
    id: Uuid,
    receive: oneshot::Receiver<Ack>,
}

pub(super) enum Stop {
    User(Ack),
    Shutdown,
}

impl Lease {
    pub(super) async fn race<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Stop> {
        tokio::select! {
            biased;
            Ok(ack) = &mut self.receive => Err(Stop::User(ack)),
            () = self.active.stopped() => Err(Stop::Shutdown),
            output = work => Ok(output),
        }
    }

    pub(super) fn seal(&mut self) {
        self.receive.close();
        // 本轮工作赢得终态时，立即退回在最后一次轮询后到达的请求。
        let _ = self.receive.try_recv();
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.active.0.requests.lock().unwrap().remove(&self.id);
    }
}
