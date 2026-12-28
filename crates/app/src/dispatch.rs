//! Per-session dispatch. Each Io owns exactly one immutable content installation.
//! A transport never changes roots while the same Io is alive.
use super::Io;
use engine_streaming::requests::{
    AccessScope, Priority, RequestId, RequestIdentity, RequestScheduler, SchedulerConfig,
    Subscriber, Work,
};
use std::collections::HashMap;

const READS: usize = 8;
const QUEUE: usize = 256;

/// Internal state of the platform adapters. Construct with Default alongside Io.
pub struct AssetDispatch {
    queue: RequestScheduler,
    issued: HashMap<String, RequestId>,
    retired: Option<String>,
}

impl Default for AssetDispatch {
    fn default() -> Self {
        Self {
            queue: RequestScheduler::new(SchedulerConfig {
                max_queue: QUEUE,
                max_concurrent_reads: READS,
                max_concurrent_decodes: READS,
                // A transport error is terminal here. The content source knows
                // whether retrying it is safe (e.g. checksum vs connection loss).
                retry_limit: 0,
            }),
            issued: HashMap::new(),
            retired: None,
        }
    }
}

impl Io {
    pub(super) fn schedule(&mut self, path: &str, priority: i32) -> bool {
        if self.files.contains_key(path) {
            return true;
        }
        if self
            .dispatch
            .retired
            .as_ref()
            .is_some_and(|prefix| path.starts_with(prefix))
            || self.pending.contains(path)
        {
            return false;
        }
        let identity = RequestIdentity::new(path, AccessScope::Private(0));
        // One consumer per unique host key. Multiple readers of the same
        // immutable slot already share the result via Io.files.
        if let Err(error) =
            self.dispatch
                .queue
                .subscribe(Subscriber::new(path, 1), identity, Priority(priority))
        {
            self.error
                .get_or_insert_with(|| format!("Asset request rejected: {error:?}"));
            return false;
        }
        self.pending.insert(path.to_owned());
        self.dispatch_work();
        false
    }

    fn dispatch_work(&mut self) {
        // Host adapters can return decoded scene roots or raw bytes. In either
        // case the response is already ready to transfer to the consumer.
        while let Some(work) = self.dispatch.queue.next_work() {
            match work {
                Work::Read { id, identity } => {
                    let key = identity.key.as_str().to_owned();
                    self.dispatch.issued.insert(key.clone(), id);
                    self.requests.push(key);
                }
                Work::Decode { id, .. } => {
                    self.dispatch.queue.complete_decode(id, true);
                }
            }
        }
    }

    pub(super) fn finish_asset(&mut self, path: &str, ok: bool) -> bool {
        let Some(id) = self.dispatch.issued.remove(path) else {
            return false;
        };
        self.pending.remove(path);
        self.dispatch.queue.complete_read(id, ok);
        self.dispatch_work();
        self.dispatch
            .queue
            .take_ready()
            .iter()
            .any(|delivery| delivery.id == id)
    }

    /// Irreversibly retire one namespace for this installation. Used when
    /// keeping an already installed scene during loss of the optional source.
    /// The next installation receives a fresh Io and independent transport.
    pub fn retire_assets(&mut self, prefix: &str) {
        if prefix.is_empty() || self.dispatch.retired.is_some() {
            return;
        }
        self.dispatch.retired = Some(prefix.to_owned());
        for key in self.pending.extract_if(|key| key.starts_with(prefix)) {
            self.dispatch.queue.cancel_generation(&key, 1);
            self.dispatch.issued.remove(&key);
        }
        self.requests.retain(|key| !key.starts_with(prefix));
        self.dispatch_work();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_backpressure_and_retirement_preserve_other_namespaces() {
        let mut io = Io::default();
        for i in 0..70 {
            let key = format!("optional/{i}");
            assert!(!io.need(&key));
            assert!(!io.need(&key));
        }
        assert_eq!(io.requests.len(), READS);
        assert_eq!(io.pending.len(), 70);
        assert!(!io.need("required/track"));
        let issued = std::mem::take(&mut io.requests);
        io.retire_assets("optional/");
        assert_eq!(io.requests, ["required/track"]);
        for key in issued {
            io.deliver(key, Err("stale".into()));
        }
        assert!(io.error.is_none());
        io.deliver("required/track".into(), Ok(vec![7]));
        assert!(io.need("required/track"));
        assert!(!io.need("optional/0"));
        assert!(io.pending.is_empty());
        assert_eq!(io.dispatch.queue.live_subscriptions(), 0);
    }

    #[test]
    fn queue_is_bounded_and_root_preempts_waiting_detail() {
        let mut io = Io::default();
        for i in 0..QUEUE - 1 {
            io.range("atlas", i, 1);
        }
        io.schedule("root", 4);
        io.need("overflow");
        assert_eq!(io.pending.len(), QUEUE);
        assert!(io.error.as_deref().unwrap().contains("QueueFull"));
        let path = io.requests.remove(0);
        io.deliver(path, Ok(vec![0]));
        assert_eq!(io.requests.last().unwrap(), "root");
    }
}
