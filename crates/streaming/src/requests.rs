//! Bounded host-driven request scheduler. Identity is an immutable content key
//! plus access scope. Work starts only when the host asks for the next action.

use std::collections::HashMap;

/// Owner names and content keys longer than this are rejected.
const MAX_STRING_LEN: usize = 256;

/// Immutable content identity supplied by the host.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ContentKey(String);

impl ContentKey {
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Shared reads may coalesce. Each private scope stays isolated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum AccessScope {
    Shared,
    Private(u64),
}

/// Request identity used for in-flight deduplication.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct RequestIdentity {
    pub key: ContentKey,
    pub scope: AccessScope,
}

impl RequestIdentity {
    pub fn new(key: impl Into<String>, scope: AccessScope) -> Self {
        Self {
            key: ContentKey::new(key),
            scope,
        }
    }
}

/// Unique issuance id. Reused keys still receive a fresh id.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RequestId(u64);

impl RequestId {
    pub fn get(self) -> u64 {
        self.0
    }
}

/// Named subscriber with the generation that still wants the result.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Subscriber {
    pub owner: String,
    pub generation: u64,
}

impl Subscriber {
    pub fn new(owner: impl Into<String>, generation: u64) -> Self {
        Self {
            owner: owner.into(),
            generation,
        }
    }
}

/// Higher values start first. Equal priority keeps insertion order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Priority(pub i32);

/// Host-visible bounds. The queue cap counts live subscribers and undelivered results.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SchedulerConfig {
    pub max_queue: usize,
    pub max_concurrent_reads: usize,
    pub max_concurrent_decodes: usize,
    pub retry_limit: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubscribeError {
    QueueFull,
    StaleGeneration,
    Invalid,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Work {
    Read {
        id: RequestId,
        identity: RequestIdentity,
    },
    Decode {
        id: RequestId,
        identity: RequestIdentity,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Delivery {
    pub subscriber: Subscriber,
    pub identity: RequestIdentity,
    pub id: RequestId,
    pub ok: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Queued,
    Reading,
    AwaitingDecode,
    Decoding,
}

struct Job {
    id: RequestId,
    identity: RequestIdentity,
    priority: Priority,
    phase: Phase,
    retries: u32,
    seq: u64,
    subscribers: Vec<Subscriber>,
}

/// Pull-based scheduler. Subscribe, complete and cancel never start IO.
pub struct RequestScheduler {
    config: SchedulerConfig,
    next_id: u64,
    next_seq: u64,
    jobs: HashMap<RequestId, Job>,
    by_identity: HashMap<RequestIdentity, RequestId>,
    owner_generation: HashMap<String, u64>,
    ready: Vec<Delivery>,
    reads_in_flight: usize,
    decodes_in_flight: usize,
}

impl RequestScheduler {
    pub fn new(config: SchedulerConfig) -> Self {
        Self {
            config,
            next_id: 1,
            next_seq: 1,
            jobs: HashMap::new(),
            by_identity: HashMap::new(),
            owner_generation: HashMap::new(),
            ready: Vec::new(),
            reads_in_flight: 0,
            decodes_in_flight: 0,
        }
    }

    pub fn live_subscriptions(&self) -> usize {
        self.jobs
            .values()
            .map(|job| job.subscribers.len())
            .sum::<usize>()
            + self.ready.len()
    }

    pub fn reads_in_flight(&self) -> usize {
        self.reads_in_flight
    }

    pub fn decodes_in_flight(&self) -> usize {
        self.decodes_in_flight
    }

    pub fn subscribe(
        &mut self,
        subscriber: Subscriber,
        identity: RequestIdentity,
        priority: Priority,
    ) -> Result<(), SubscribeError> {
        if subscriber.owner.len() > MAX_STRING_LEN || identity.key.as_str().len() > MAX_STRING_LEN {
            return Err(SubscribeError::Invalid);
        }
        if let Some(&current) = self.owner_generation.get(&subscriber.owner) {
            if subscriber.generation < current {
                return Err(SubscribeError::StaleGeneration);
            }
        }
        let already = self.by_identity.get(&identity).is_some_and(|id| {
            self.jobs
                .get(id)
                .is_some_and(|job| job.subscribers.iter().any(|s| s == &subscriber))
        });
        let replacing = self
            .owner_generation
            .get(&subscriber.owner)
            .copied()
            .filter(|&current| subscriber.generation > current);
        let occupied = match replacing {
            Some(current) => self.occupancy_without_generation(&subscriber.owner, current),
            None => self.live_subscriptions(),
        };
        if !already && occupied >= self.config.max_queue {
            return Err(SubscribeError::QueueFull);
        }
        if let Some(current) = replacing {
            self.cancel_generation(&subscriber.owner, current);
        }
        self.remember_generation(subscriber.owner.clone(), subscriber.generation);

        if let Some(&id) = self.by_identity.get(&identity) {
            if let Some(job) = self.jobs.get_mut(&id) {
                if !job.subscribers.iter().any(|s| s == &subscriber) {
                    job.subscribers.push(subscriber);
                }
                if priority > job.priority {
                    job.priority = priority;
                }
            }
            return Ok(());
        }

        let id = RequestId(self.next_id);
        self.next_id += 1;
        let seq = self.next_seq;
        self.next_seq += 1;
        self.by_identity.insert(identity.clone(), id);
        self.jobs.insert(
            id,
            Job {
                id,
                identity,
                priority,
                phase: Phase::Queued,
                retries: 0,
                seq,
                subscribers: vec![subscriber],
            },
        );
        Ok(())
    }

    /// Drop every subscription for this owner at the given generation.
    pub fn cancel_generation(&mut self, owner: &str, generation: u64) {
        let ids: Vec<RequestId> = self.jobs.keys().copied().collect();
        for id in ids {
            let empty = if let Some(job) = self.jobs.get_mut(&id) {
                job.subscribers
                    .retain(|s| !(s.owner == owner && s.generation == generation));
                job.subscribers.is_empty()
            } else {
                false
            };
            if empty {
                self.abandon(id);
            }
        }
        self.ready.retain(|delivery| {
            !(delivery.subscriber.owner == owner && delivery.subscriber.generation == generation)
        });
        if self.owner_generation.get(owner).copied() == Some(generation) {
            self.owner_generation.remove(owner);
        }
    }

    /// Record a newer owner generation and cancel older subscriptions.
    pub fn set_generation(&mut self, owner: impl Into<String>, generation: u64) {
        let owner = owner.into();
        if owner.len() > MAX_STRING_LEN {
            return;
        }
        if let Some(&current) = self.owner_generation.get(&owner) {
            if generation <= current {
                return;
            }
            self.cancel_generation(&owner, current);
        }
        self.remember_generation(owner, generation);
    }

    /// Start at most one read or decode when a slot is free.
    pub fn next_work(&mut self) -> Option<Work> {
        if self.decodes_in_flight < self.config.max_concurrent_decodes {
            if let Some(id) = self.best(Phase::AwaitingDecode) {
                let job = self.jobs.get_mut(&id).unwrap();
                job.phase = Phase::Decoding;
                self.decodes_in_flight += 1;
                return Some(Work::Decode {
                    id,
                    identity: job.identity.clone(),
                });
            }
        }
        if self.reads_in_flight < self.config.max_concurrent_reads {
            if let Some(id) = self.best(Phase::Queued) {
                let job = self.jobs.get_mut(&id).unwrap();
                job.phase = Phase::Reading;
                self.reads_in_flight += 1;
                return Some(Work::Read {
                    id,
                    identity: job.identity.clone(),
                });
            }
        }
        None
    }

    /// Accept a read result for `id`. Stale or cancelled ids are ignored.
    pub fn complete_read(&mut self, id: RequestId, ok: bool) -> bool {
        let Some(job) = self.jobs.get_mut(&id) else {
            return false;
        };
        if job.phase != Phase::Reading {
            return false;
        }
        self.reads_in_flight = self.reads_in_flight.saturating_sub(1);
        if ok {
            job.phase = Phase::AwaitingDecode;
            true
        } else {
            self.retry_or_fail(id);
            true
        }
    }

    /// Accept a decode result for `id`. Stale or cancelled ids are ignored.
    pub fn complete_decode(&mut self, id: RequestId, ok: bool) -> bool {
        let Some(job) = self.jobs.get_mut(&id) else {
            return false;
        };
        if job.phase != Phase::Decoding {
            return false;
        }
        self.decodes_in_flight = self.decodes_in_flight.saturating_sub(1);
        if ok {
            self.finish(id, true);
            true
        } else {
            self.retry_or_fail(id);
            true
        }
    }

    /// Fail immediately, including remaining retry budget.
    pub fn fail(&mut self, id: RequestId) -> bool {
        let Some(job) = self.jobs.get(&id) else {
            return false;
        };
        match job.phase {
            Phase::Reading => {
                self.reads_in_flight = self.reads_in_flight.saturating_sub(1);
            }
            Phase::Decoding => {
                self.decodes_in_flight = self.decodes_in_flight.saturating_sub(1);
            }
            Phase::Queued | Phase::AwaitingDecode => {}
        }
        self.finish(id, false);
        true
    }

    pub fn take_ready(&mut self) -> Vec<Delivery> {
        std::mem::take(&mut self.ready)
    }

    fn best(&self, phase: Phase) -> Option<RequestId> {
        self.jobs
            .values()
            .filter(|job| job.phase == phase)
            .max_by(|a, b| {
                a.priority
                    .cmp(&b.priority)
                    .then(a.seq.cmp(&b.seq).reverse())
            })
            .map(|job| job.id)
    }

    fn retry_or_fail(&mut self, id: RequestId) {
        let retry = self.jobs.get(&id).is_some_and(|job| {
            job.retries < self.config.retry_limit && !job.subscribers.is_empty()
        });
        if retry {
            let Some(mut job) = self.jobs.remove(&id) else {
                return;
            };
            job.retries += 1;
            job.phase = Phase::Queued;
            let new_id = RequestId(self.next_id);
            self.next_id += 1;
            job.id = new_id;
            job.seq = self.next_seq;
            self.next_seq += 1;
            self.by_identity.insert(job.identity.clone(), new_id);
            self.jobs.insert(new_id, job);
        } else {
            self.finish(id, false);
        }
    }

    fn finish(&mut self, id: RequestId, ok: bool) {
        let Some(job) = self.jobs.remove(&id) else {
            return;
        };
        self.by_identity.remove(&job.identity);
        for subscriber in job.subscribers {
            self.ready.push(Delivery {
                subscriber,
                identity: job.identity.clone(),
                id,
                ok,
            });
        }
    }

    fn abandon(&mut self, id: RequestId) {
        let Some(job) = self.jobs.remove(&id) else {
            return;
        };
        self.by_identity.remove(&job.identity);
        match job.phase {
            Phase::Reading => {
                self.reads_in_flight = self.reads_in_flight.saturating_sub(1);
            }
            Phase::Decoding => {
                self.decodes_in_flight = self.decodes_in_flight.saturating_sub(1);
            }
            Phase::Queued | Phase::AwaitingDecode => {}
        }
    }

    fn occupancy_without_generation(&self, owner: &str, generation: u64) -> usize {
        let jobs = self
            .jobs
            .values()
            .map(|job| {
                job.subscribers
                    .iter()
                    .filter(|subscriber| {
                        !(subscriber.owner == owner && subscriber.generation == generation)
                    })
                    .count()
            })
            .sum::<usize>();
        let ready = self
            .ready
            .iter()
            .filter(|delivery| {
                !(delivery.subscriber.owner == owner
                    && delivery.subscriber.generation == generation)
            })
            .count();
        jobs + ready
    }

    fn owner_is_active(&self, owner: &str) -> bool {
        self.jobs.values().any(|job| {
            job.subscribers
                .iter()
                .any(|subscriber| subscriber.owner == owner)
        }) || self
            .ready
            .iter()
            .any(|delivery| delivery.subscriber.owner == owner)
    }

    fn remember_generation(&mut self, owner: String, generation: u64) {
        if owner.len() > MAX_STRING_LEN {
            return;
        }
        let cap = self.config.max_queue.max(1);
        if !self.owner_generation.contains_key(&owner) && self.owner_generation.len() >= cap {
            let idle = self
                .owner_generation
                .keys()
                .cloned()
                .find(|existing| !self.owner_is_active(existing));
            // No free metadata slot implies every subscriber slot is in use.
            // An unsolicited generation hint cannot evict a live owner.
            let Some(idle) = idle else { return };
            self.owner_generation.remove(&idle);
        }
        self.owner_generation.insert(owner, generation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scheduler(queue: usize, reads: usize, decodes: usize, retries: u32) -> RequestScheduler {
        RequestScheduler::new(SchedulerConfig {
            max_queue: queue,
            max_concurrent_reads: reads,
            max_concurrent_decodes: decodes,
            retry_limit: retries,
        })
    }

    fn shared(key: &str) -> RequestIdentity {
        RequestIdentity::new(key, AccessScope::Shared)
    }

    fn private(key: &str, scope: u64) -> RequestIdentity {
        RequestIdentity::new(key, AccessScope::Private(scope))
    }

    fn read_id(work: Work) -> RequestId {
        match work {
            Work::Read { id, .. } => id,
            Work::Decode { .. } => panic!("expected a read"),
        }
    }

    fn decode_id(work: Work) -> RequestId {
        match work {
            Work::Decode { id, .. } => id,
            Work::Read { .. } => panic!("expected a decode"),
        }
    }

    #[test]
    fn sharing_coalesces_one_in_flight_read() {
        let mut s = scheduler(4, 2, 1, 0);
        s.subscribe(Subscriber::new("a", 1), shared("mesh"), Priority(1))
            .unwrap();
        s.subscribe(Subscriber::new("b", 1), shared("mesh"), Priority(1))
            .unwrap();
        assert_eq!(s.reads_in_flight(), 0);
        let id = read_id(s.next_work().unwrap());
        assert!(s.next_work().is_none());
        assert_eq!(s.reads_in_flight(), 1);
        assert!(s.complete_read(id, true));
        let decode = decode_id(s.next_work().unwrap());
        assert_eq!(decode, id);
        assert!(s.complete_decode(decode, true));
        let mut ready = s.take_ready();
        ready.sort_by(|a, b| a.subscriber.owner.cmp(&b.subscriber.owner));
        assert_eq!(ready.len(), 2);
        assert!(ready.iter().all(|d| d.ok && d.id == id));
        assert_eq!(ready[0].subscriber.owner, "a");
        assert_eq!(ready[1].subscriber.owner, "b");
    }

    #[test]
    fn cancellation_drops_owner_generation_and_frees_the_slot() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("view", 3), shared("a"), Priority(1))
            .unwrap();
        s.subscribe(Subscriber::new("view", 3), shared("b"), Priority(0))
            .unwrap();
        let first = read_id(s.next_work().unwrap());
        s.cancel_generation("view", 3);
        assert_eq!(s.live_subscriptions(), 0);
        assert_eq!(s.reads_in_flight(), 0);
        s.subscribe(Subscriber::new("other", 1), shared("c"), Priority(1))
            .unwrap();
        let next = s.next_work().unwrap();
        match next {
            Work::Read { identity, .. } => assert_eq!(identity.key.as_str(), "c"),
            Work::Decode { .. } => panic!("cancelled read must not decode"),
        }
        assert!(!s.complete_read(first, true));
        assert!(s.take_ready().is_empty());
    }

    #[test]
    fn priority_starts_the_urgent_queued_read_first() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("low", 1), shared("low"), Priority(1))
            .unwrap();
        s.subscribe(Subscriber::new("high", 1), shared("high"), Priority(9))
            .unwrap();
        match s.next_work().unwrap() {
            Work::Read { identity, .. } => assert_eq!(identity.key.as_str(), "high"),
            Work::Decode { .. } => panic!("queued work is a read"),
        }
        assert!(s.next_work().is_none());
    }

    #[test]
    fn stale_completion_is_discarded_after_key_reuse() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("a", 1), shared("tile"), Priority(1))
            .unwrap();
        let stale = read_id(s.next_work().unwrap());
        s.cancel_generation("a", 1);
        s.subscribe(Subscriber::new("a", 2), shared("tile"), Priority(1))
            .unwrap();
        let fresh = read_id(s.next_work().unwrap());
        assert_ne!(stale, fresh);
        assert!(!s.complete_read(stale, true));
        assert_eq!(s.reads_in_flight(), 1);
        assert!(s.take_ready().is_empty());
        assert!(s.complete_read(fresh, true));
        let decode = decode_id(s.next_work().unwrap());
        assert_eq!(decode, fresh);
        assert!(s.complete_decode(fresh, true));
        let ready = s.take_ready();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, fresh);
        assert_eq!(ready[0].subscriber.generation, 2);
    }

    #[test]
    fn overload_rejects_extra_subscribers_and_caps_concurrency() {
        let mut s = scheduler(2, 1, 1, 0);
        s.subscribe(Subscriber::new("a", 1), shared("one"), Priority(1))
            .unwrap();
        s.subscribe(Subscriber::new("b", 1), shared("one"), Priority(1))
            .unwrap();
        assert_eq!(
            s.subscribe(Subscriber::new("c", 1), shared("two"), Priority(1)),
            Err(SubscribeError::QueueFull)
        );
        let first = read_id(s.next_work().unwrap());
        assert!(s.next_work().is_none());
        assert!(s.complete_read(first, true));
        let decode = decode_id(s.next_work().unwrap());
        assert!(s.next_work().is_none());
        assert_eq!(s.decodes_in_flight(), 1);
        assert!(s.complete_decode(decode, true));
        assert_eq!(s.take_ready().len(), 2);
        s.subscribe(Subscriber::new("c", 1), shared("two"), Priority(1))
            .unwrap();
        assert!(matches!(s.next_work(), Some(Work::Read { .. })));
    }

    #[test]
    fn two_private_scopes_do_not_share_a_read() {
        let mut s = scheduler(4, 2, 2, 0);
        s.subscribe(Subscriber::new("left", 1), private("asset", 1), Priority(1))
            .unwrap();
        s.subscribe(
            Subscriber::new("right", 1),
            private("asset", 2),
            Priority(1),
        )
        .unwrap();
        let mut keys = Vec::new();
        for _ in 0..2 {
            match s.next_work().unwrap() {
                Work::Read { identity, .. } => keys.push(identity.scope),
                Work::Decode { .. } => panic!("private scopes still need reads"),
            }
        }
        assert!(s.next_work().is_none());
        keys.sort_by_key(|scope| match scope {
            AccessScope::Private(id) => *id,
            AccessScope::Shared => 0,
        });
        assert_eq!(keys, vec![AccessScope::Private(1), AccessScope::Private(2)]);
        assert_eq!(s.reads_in_flight(), 2);
    }

    #[test]
    fn retry_limit_fails_after_the_configured_attempts() {
        let mut s = scheduler(2, 1, 1, 1);
        s.subscribe(Subscriber::new("a", 1), shared("pack"), Priority(1))
            .unwrap();
        let first = read_id(s.next_work().unwrap());
        assert!(s.complete_read(first, false));
        assert!(s.take_ready().is_empty());
        let retry = read_id(s.next_work().unwrap());
        assert_ne!(retry, first);
        assert!(!s.complete_read(first, true));
        assert!(s.complete_read(retry, false));
        let ready = s.take_ready();
        assert_eq!(ready.len(), 1);
        assert!(!ready[0].ok);
        assert!(s.next_work().is_none());
    }

    #[test]
    fn work_starts_only_when_the_host_asks() {
        let mut s = scheduler(2, 1, 1, 0);
        s.subscribe(Subscriber::new("a", 1), shared("lazy"), Priority(1))
            .unwrap();
        assert_eq!(s.reads_in_flight(), 0);
        assert_eq!(s.decodes_in_flight(), 0);
        let id = read_id(s.next_work().unwrap());
        assert!(s.complete_read(id, true));
        assert_eq!(s.decodes_in_flight(), 0);
        assert!(matches!(s.next_work(), Some(Work::Decode { .. })));
    }

    #[test]
    fn joining_subscriber_raises_queued_priority() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("early", 1), shared("wait"), Priority(1))
            .unwrap();
        s.subscribe(Subscriber::new("other", 1), shared("later"), Priority(2))
            .unwrap();
        s.subscribe(Subscriber::new("boost", 1), shared("wait"), Priority(8))
            .unwrap();
        match s.next_work().unwrap() {
            Work::Read { identity, .. } => assert_eq!(identity.key.as_str(), "wait"),
            Work::Decode { .. } => panic!("expected a read"),
        }
    }

    #[test]
    fn completed_bytes_are_bounded_and_revocable_before_install() {
        let mut s = scheduler(1, 1, 1, 0);
        s.subscribe(Subscriber::new("a", 1), private("pack", 7), Priority(1))
            .unwrap();
        let id = read_id(s.next_work().unwrap());
        assert!(s.complete_read(id, true));
        assert!(!s.complete_decode(id, true));
        assert_eq!(decode_id(s.next_work().unwrap()), id);
        assert!(s.complete_decode(id, true));
        assert_eq!(
            s.subscribe(Subscriber::new("b", 1), shared("next"), Priority(1)),
            Err(SubscribeError::QueueFull)
        );
        s.cancel_generation("a", 1);
        assert!(s.take_ready().is_empty());
        s.subscribe(Subscriber::new("b", 1), shared("next"), Priority(1))
            .unwrap();
    }

    #[test]
    fn equal_priority_fifo_respects_insertion_order() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("first", 1), shared("one"), Priority(5))
            .unwrap();
        s.subscribe(Subscriber::new("second", 1), shared("two"), Priority(5))
            .unwrap();
        match s.next_work().unwrap() {
            Work::Read { identity, .. } => assert_eq!(identity.key.as_str(), "one"),
            Work::Decode { .. } => panic!("expected read"),
        }
    }

    #[test]
    fn cancel_last_owner_during_decode_releases_slot_and_ignores_stale_completion() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("solo", 1), shared("blob"), Priority(1))
            .unwrap();
        let id = read_id(s.next_work().unwrap());
        assert!(s.complete_read(id, true));
        let decode_id = decode_id(s.next_work().unwrap());
        assert_eq!(decode_id, id);
        assert_eq!(s.decodes_in_flight(), 1);
        s.cancel_generation("solo", 1);
        assert_eq!(s.decodes_in_flight(), 0);
        assert_eq!(s.live_subscriptions(), 0);
        assert!(!s.complete_decode(id, true));
        assert!(s.take_ready().is_empty());
        s.subscribe(Subscriber::new("solo", 2), shared("blob"), Priority(1))
            .unwrap();
        assert_eq!(s.reads_in_flight(), 0);
        let fresh = read_id(s.next_work().unwrap());
        assert_ne!(fresh, id);
    }

    #[test]
    fn late_read_completion_after_abandon_does_not_change_in_flight() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("x", 1), shared("k"), Priority(1))
            .unwrap();
        let stale = read_id(s.next_work().unwrap());
        assert_eq!(s.reads_in_flight(), 1);
        s.cancel_generation("x", 1);
        assert_eq!(s.reads_in_flight(), 0);
        assert!(!s.complete_read(stale, true));
        assert_eq!(s.reads_in_flight(), 0);
        assert!(!s.complete_read(stale, false));
        assert_eq!(s.reads_in_flight(), 0);
    }

    #[test]
    fn cancel_generation_strips_undelivered_ready_before_take() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("hold", 1), shared("done"), Priority(1))
            .unwrap();
        let id = read_id(s.next_work().unwrap());
        assert!(s.complete_read(id, true));
        let dec = decode_id(s.next_work().unwrap());
        assert!(s.complete_decode(dec, true));
        assert_eq!(s.live_subscriptions(), 1);
        s.cancel_generation("hold", 1);
        assert_eq!(s.live_subscriptions(), 0);
        assert!(s.take_ready().is_empty());
    }

    #[test]
    fn retry_yields_to_older_queued_peer_at_equal_priority() {
        let mut s = scheduler(4, 1, 1, 1);
        s.subscribe(Subscriber::new("a", 1), shared("first"), Priority(3))
            .unwrap();
        s.subscribe(Subscriber::new("b", 1), shared("second"), Priority(3))
            .unwrap();
        let failing = read_id(s.next_work().unwrap());
        match s.jobs.get(&failing) {
            Some(job) => assert_eq!(job.identity.key.as_str(), "first"),
            None => panic!("job missing"),
        }
        assert!(s.complete_read(failing, false));
        assert!(s.take_ready().is_empty());
        assert_eq!(s.reads_in_flight(), 0);
        match s.next_work().unwrap() {
            Work::Read { identity, .. } => assert_eq!(identity.key.as_str(), "second"),
            Work::Decode { .. } => panic!("retry must not jump ahead of older queued peer"),
        }
    }

    #[test]
    fn cancel_last_owner_then_resubscribe_same_key_no_stale_delivery() {
        let mut s = scheduler(4, 1, 1, 0);
        s.subscribe(Subscriber::new("u", 1), shared("tex"), Priority(1))
            .unwrap();
        let old = read_id(s.next_work().unwrap());
        s.cancel_generation("u", 1);
        s.subscribe(Subscriber::new("u", 2), shared("tex"), Priority(1))
            .unwrap();
        let new_id = read_id(s.next_work().unwrap());
        assert_ne!(old, new_id);
        assert!(!s.complete_read(old, true));
        assert!(s.complete_read(new_id, true));
        let dec = decode_id(s.next_work().unwrap());
        assert_eq!(dec, new_id);
        assert!(s.complete_decode(new_id, true));
        let ready = s.take_ready();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].subscriber.generation, 2);
        assert_eq!(ready[0].id, new_id);
    }

    #[test]
    fn stale_decode_ignored_after_retry_rekeys_read() {
        let mut s = scheduler(2, 1, 1, 1);
        s.subscribe(Subscriber::new("a", 1), shared("p"), Priority(1))
            .unwrap();
        let first = read_id(s.next_work().unwrap());
        assert!(s.complete_read(first, false));
        let retry = read_id(s.next_work().unwrap());
        assert_ne!(first, retry);
        assert!(!s.complete_decode(first, true));
        assert_eq!(s.decodes_in_flight(), 0);
    }
}
