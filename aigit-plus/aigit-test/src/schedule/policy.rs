//! Rank only new, independent roots. Resource checks happen after selection,
//! never while comparing jobs or estimating their durations.

use super::super::WAIT;
use super::{Job, Reservations, Result};
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) fn can_start<'a>(
    caller: &Job,
    fresh: Vec<&'a Job>,
    occupants: impl Iterator<Item = &'a Job>,
    mut slots: usize,
    resources: &mut Reservations<'a>,
) -> Result<bool> {
    let mut used = HashMap::<&str, usize>::new();
    let mut estimates = Vec::new();
    for job in occupants {
        // Keep the same reference duration when a selected caller wakes up
        // before another winner of the same batch.
        estimates.extend(job.estimated_ms);
        if let Some(agent) = job.agent.as_deref() {
            *used.entry(agent).or_default() += 1;
        }
    }

    // A lower-ranked winner can wake first. Charging its agent immediately
    // could then give a rival the higher-ranked winner's output. Only those
    // contested outputs need the first winner to claim its place in person.
    let mut contested = HashSet::new();
    let mut lines = HashMap::<Option<&str>, Vec<&Job>>::new();
    for job in fresh {
        if slots > 1 && caller.agent.is_some() && caller.agent != job.agent
            && let Some(resource) = &job.resource
        {
            contested.insert(resource);
        }
        estimates.extend(job.estimated_ms);
        lines.entry(job.agent.as_deref()).or_default().push(job);
    }
    // One typical job per occupied place. Use the upper median so a single
    // long outlier in a larger queue does not set the price for everyone.
    let middle = estimates.len() / 2;
    let median = (!estimates.is_empty()).then(|| *estimates.select_nth_unstable(middle).1);
    let score = |job: &Job, occupied: usize| {
        let value = match median {
            Some(typical) => {
                u128::from(job.submitted_at_ms)
                    + u128::from(job.estimated_ms.unwrap_or(typical))
                    + occupied as u128 * u128::from(typical.max(1))
            }
            // With no samples, share a polling round among agents. An agent
            // already using a slot must still be able to age past new jobs.
            None => u128::from(job.submitted_at_ms) / WAIT.as_millis() + occupied as u128,
        };
        (value, job.order)
    };

    // A place changes every score in one line by the same amount. Merge
    // sorted lines by their heads instead of rescanning for every slot.
    // Anonymous jobs share only the sort, never an occupancy charge.
    let mut heads = BTreeMap::new();
    for (agent, mut line) in lines {
        let occupied = agent.and_then(|id| used.get(id)).copied().unwrap_or(0);
        line.sort_unstable_by_key(|job| score(job, occupied));
        let mut rest = line.into_iter();
        if let Some(first) = rest.next() {
            heads.insert(score(first, occupied), (first, rest, occupied));
        }
    }
    while let Some((_, (job, mut rest, mut occupied))) = heads.pop_first() {
        if job.id == caller.id {
            return resources.reserve(job);
        }
        // A failed lock lookup is reported by that job's own caller.
        if resources.reserve(job).unwrap_or(false) {
            if job.agent == caller.agent
                && job.resource.as_ref().is_some_and(|r| contested.contains(r))
            {
                return Ok(false);
            }
            slots -= 1;
            if slots == 0 {
                return Ok(false);
            }
            if job.agent.is_some() {
                occupied += 1;
            }
        }
        if let Some(next) = rest.next() {
            heads.insert(score(next, occupied), (next, rest, occupied));
        }
    }
    Ok(false)
}
