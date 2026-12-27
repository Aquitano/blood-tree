//! What a search in the live index is asked, and what comes back.

use std::sync::atomic::AtomicBool;
use std::time::{Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::{Index, Order};
use crate::query::{Dialect, Query, QueryError};
use crate::scan::Flags;

/// How a drive is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Live,
    /// Unplugged or locked. What was on it stays listed.
    Away,
    /// Too much changed while nobody watched, so only a new scan can tell what is on it.
    Outdated,
    /// As it was when the index was saved, because nothing follows it.
    Saved,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Request {
    pub query: String,
    pub order: Order,
    pub limit: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub path: String,
    pub size: u64,
    pub modified: u32,
    pub flags: u16,
}

impl Row {
    pub fn flags(&self) -> Flags {
        Flags(self.flags)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Answer {
    pub total: usize,
    pub rows: Vec<Row>,
    /// Every drive with how it is doing.
    pub drives: Vec<(String, Health)>,
    /// How long the search itself took, in milliseconds.
    pub took: f64,
}

impl Index {
    /// `health` has one entry for each volume.
    pub fn answer(&self, request: &Request, health: &[Health]) -> Result<Answer, QueryError> {
        let query = Query::parse_for(Dialect::Live, &request.query, SystemTime::now())?;
        let started = Instant::now();
        let found = self.search(&query, request.order, request.limit, &AtomicBool::new(false));
        let took = started.elapsed().as_secs_f64() * 1e3;
        let row = |&id: &u32| {
            let info = self.info(id);
            Row { path: self.path(id), size: info.size, modified: info.modified, flags: info.flags.0 }
        };
        let drives = self.volumes.iter().map(|v| v.label().to_owned()).zip(health.iter().copied()).collect();
        Ok(Answer { total: found.total, rows: found.ids.iter().map(row).collect(), drives, took })
    }
}
