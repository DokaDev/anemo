//! A fixed-size history of samples for the graphs, oldest first. A gap (no reading) is kept as
//! `None` so time stays even.

#[cfg(test)]
mod tests;

use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub struct Ring {
    cap: usize,
    data: VecDeque<Option<f64>>,
}

impl Ring {
    /// A history of at most `cap` samples. Panics on 0.
    pub fn new(cap: usize) -> Ring {
        assert!(cap > 0, "a history holds at least one sample");
        Ring { cap, data: VecDeque::with_capacity(cap) }
    }

    /// Adds the newest sample, dropping the oldest when full.
    pub fn push(&mut self, v: Option<f64>) {
        if self.data.len() == self.cap {
            self.data.pop_front();
        }
        self.data.push_back(v);
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// The newest sample, when it is a reading.
    pub fn last(&self) -> Option<f64> {
        self.data.back().copied().flatten()
    }

    /// The newest `n` samples (or all when fewer), oldest first.
    pub fn tail(&self, n: usize) -> impl Iterator<Item = Option<f64>> + '_ {
        self.data.iter().copied().skip(self.data.len().saturating_sub(n))
    }
}
