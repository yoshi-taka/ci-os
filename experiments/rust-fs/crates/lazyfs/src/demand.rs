//! Demand-chunk state machine for lazyfs.
//!
//! A read spanning several chunks registers the whole range at once. All
//! missing chunks become Fetching and enter the queue together, so workers can
//! fetch them in parallel and `pop_group` can coalesce adjacent ones into one
//! HTTP Range request. Before this, `read` waited for each chunk in turn, so a
//! multi-chunk read was serialized even when workers/merge were configured.
//!
//! No I/O or locking here: the caller holds the mutex while calling in, and
//! waits on its condvar for completion. Pure enough for standalone tests.

use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum St {
    Missing,
    Fetching,
    Ready,
    Failed,
}

pub struct Demand {
    states: Vec<St>,
    queue: VecDeque<usize>,
    inflight: usize,
}

impl Demand {
    pub fn new(states: Vec<St>) -> Self {
        Self {
            states,
            queue: VecDeque::new(),
            inflight: 0,
        }
    }

    pub fn state(&self, c: usize) -> St {
        self.states[c]
    }

    pub fn inflight(&self) -> usize {
        self.inflight
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Register every chunk in `first..=last` for fetching, once.
    ///
    /// Chunks that are already Fetching/Ready are left untouched so concurrent
    /// reads of the same chunk share one fetch. A Failed chunk in the range
    /// returns false without queueing anything else. Returns true when the
    /// caller should wait for the requested range to become Ready.
    pub fn request_range(&mut self, first: usize, last: usize) -> bool {
        for c in first..=last {
            if self.states[c] == St::Failed {
                return false;
            }
        }
        for c in first..=last {
            if self.states[c] == St::Missing {
                self.states[c] = St::Fetching;
                self.queue.push_back(c);
            }
        }
        true
    }

    /// Queue up to `k` chunks after `after` that are still Missing. Bounded by
    /// `cap` queued chunks so a burst cannot build an unbounded backlog.
    pub fn prefetch_after(&mut self, after: usize, k: usize, cap: usize) {
        for p in (after + 1)..=after.saturating_add(k).min(self.states.len().saturating_sub(1)) {
            if self.states[p] == St::Missing && self.queue.len() < cap {
                self.states[p] = St::Fetching;
                self.queue.push_back(p);
            }
        }
    }

    /// Pop the next work group. Adjacent queued chunks are coalesced up to
    /// `merge`; a gap stops the group because a single Range request covering
    /// the gap would transfer bytes nobody asked for.
    pub fn pop_group(&mut self, merge: usize) -> Option<Vec<usize>> {
        let first = self.queue.pop_front()?;
        let mut group = vec![first];
        let max = merge.max(1);
        while group.len() < max {
            let next = *group.last().unwrap() + 1;
            if self.queue.front() == Some(&next) {
                self.queue.pop_front();
                group.push(next);
            } else {
                break;
            }
        }
        self.inflight += group.len();
        Some(group)
    }

    /// Publish decode/verify results for one group and release the waiters.
    pub fn complete(&mut self, group: &[usize], ok: &[bool]) {
        assert_eq!(group.len(), ok.len());
        for (&c, &good) in group.iter().zip(ok) {
            debug_assert_eq!(self.states[c], St::Fetching);
            self.states[c] = if good { St::Ready } else { St::Failed };
        }
        self.inflight -= ok.len();
    }
}
