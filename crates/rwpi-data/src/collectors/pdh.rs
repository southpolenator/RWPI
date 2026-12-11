//! Performance Data Helper (PDH) queries. Counters are added by English name, so
//! they work on localized Windows.

use anyhow::{bail, Context};
use windows::core::PCWSTR;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhGetRawCounterArrayW, PdhOpenQueryW,
    PDH_CALC_NEGATIVE_DENOMINATOR, PDH_CALC_NEGATIVE_TIMEBASE, PDH_CALC_NEGATIVE_VALUE,
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT, PDH_FMT_COUNTERVALUE,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY,
    PDH_MORE_DATA, PDH_RAW_COUNTER_ITEM_W,
};

/// Percentages above 100 are not capped (e.g. "% Processor Performance" in turbo).
/// Missing from the `windows` crate; value from pdh.h.
pub(crate) const PDH_FMT_NOCAP100: PDH_FMT = PDH_FMT(0x0000_8000);

/// An open query; closing it (on drop) frees its counters too.
pub(crate) struct Query(PDH_HQUERY);

impl Query {
    pub(crate) fn open() -> anyhow::Result<Self> {
        let mut query = PDH_HQUERY::default();
        // SAFETY: `query` is a valid out-pointer; a null data source means live data.
        ok(unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) }).context("PdhOpenQuery")?;
        Ok(Self(query))
    }

    /// Adds a counter by its English path; `*` as instance adds every instance.
    pub(crate) fn add(&self, path: PCWSTR) -> anyhow::Result<PDH_HCOUNTER> {
        let mut counter = PDH_HCOUNTER::default();
        // SAFETY: the query is open, `path` is a NUL-terminated string and `counter`
        // is a valid out-pointer.
        ok(unsafe { PdhAddEnglishCounterW(self.0, path, 0, &mut counter) }).with_context(
            // SAFETY: `path` is a valid NUL-terminated UTF-16 string (see above).
            || format!("PdhAddEnglishCounter({})", unsafe { path.display() }),
        )?;
        Ok(counter)
    }

    /// Takes a sample of every counter. Rate counters (per second, percentages of
    /// time) are computed between the last two collections.
    pub(crate) fn collect(&self) -> anyhow::Result<()> {
        // SAFETY: the query handle is open and owned by `self`.
        ok(unsafe { PdhCollectQueryData(self.0) }).context("PdhCollectQueryData")
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: the query is open and not used after this point.
        unsafe { PdhCloseQuery(self.0) };
    }
}

/// A PDH status code; kept as a type so callers can react to particular ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PdhError(pub(crate) u32);

impl std::fmt::Display for PdhError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PDH error {:#010x}", self.0)
    }
}

impl std::error::Error for PdhError {}

/// Whether `error` says a rate could not be computed from the last two
/// collections: PDH reports this now and then when they are close together.
pub(crate) fn is_rate_glitch(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<PdhError>(),
        Some(PdhError(
            PDH_CALC_NEGATIVE_DENOMINATOR | PDH_CALC_NEGATIVE_TIMEBASE | PDH_CALC_NEGATIVE_VALUE
        ))
    )
}

fn ok(status: u32) -> anyhow::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(PdhError(status).into())
    }
}

fn is_valid(status: u32) -> bool {
    status == PDH_CSTATUS_VALID_DATA || status == PDH_CSTATUS_NEW_DATA
}

fn formatted(counter: PDH_HCOUNTER, format: PDH_FMT) -> anyhow::Result<PDH_FMT_COUNTERVALUE> {
    let mut value = PDH_FMT_COUNTERVALUE::default();
    // SAFETY: `counter` belongs to an open query and `value` is a valid out-pointer.
    ok(unsafe { PdhGetFormattedCounterValue(counter, format, None, &mut value) })?;
    if !is_valid(value.CStatus) {
        bail!("PDH counter status {:#010x}", value.CStatus);
    }
    Ok(value)
}

pub(crate) fn read_large(counter: PDH_HCOUNTER) -> anyhow::Result<u64> {
    let value = formatted(counter, PDH_FMT_LARGE)?;
    // SAFETY: PDH_FMT_LARGE was requested, so `largeValue` is the initialized field.
    Ok(unsafe { value.Anonymous.largeValue }.max(0) as u64)
}

/// `None` while a rate cannot be computed yet (or the counter is unavailable).
pub(crate) fn read_double(counter: PDH_HCOUNTER) -> Option<f64> {
    let value = formatted(counter, PDH_FMT_DOUBLE).ok()?;
    // SAFETY: PDH_FMT_DOUBLE was requested, so `doubleValue` is the initialized field.
    Some(unsafe { value.Anonymous.doubleValue })
}

/// Every instance of a wildcard counter as (instance name, value); instances
/// without a valid value are left out. `flags` are added to `PDH_FMT_DOUBLE`.
pub(crate) fn read_array(
    counter: PDH_HCOUNTER,
    flags: PDH_FMT,
) -> anyhow::Result<Vec<(String, f64)>> {
    let format = PDH_FMT(PDH_FMT_DOUBLE.0 | flags.0);
    // u64 for the items' alignment; the instance names follow the items.
    let mut buf: Vec<u64> = Vec::new();
    let mut count = 0u32;
    // The number of instances can grow between the calls; then ask again.
    for _ in 0..3 {
        let mut size = u32::try_from(buf.len() * size_of::<u64>()).context("buffer too large")?;
        let items =
            (!buf.is_empty()).then(|| buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>());
        // SAFETY: `counter` belongs to an open query; `items` is null (size 0) or
        // writable for `size` bytes; the others are valid out-pointers.
        let status =
            unsafe { PdhGetFormattedCounterArrayW(counter, format, &mut size, &mut count, items) };
        match status {
            PDH_MORE_DATA => buf.resize((size as usize).div_ceil(size_of::<u64>()), 0),
            _ if buf.is_empty() => {
                // Succeeding without a buffer means there are no instances.
                ok(status).context("PdhGetFormattedCounterArray")?;
                return Ok(Vec::new());
            }
            _ => {
                ok(status).context("PdhGetFormattedCounterArray")?;
                let items = buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
                let mut values = Vec::with_capacity(count as usize);
                for i in 0..count as usize {
                    // SAFETY: PDH filled `count` items at the start of `buf`, which is
                    // aligned for them; each name points to a NUL-terminated string
                    // in `buf`, which is alive.
                    let item = unsafe { &*items.add(i) };
                    if is_valid(item.FmtValue.CStatus) {
                        // SAFETY: as above; PDH_FMT_DOUBLE makes `doubleValue` the
                        // initialized field.
                        let name = unsafe { item.szName.to_string() }.unwrap_or_default();
                        values.push((name, unsafe { item.FmtValue.Anonymous.doubleValue }));
                    }
                }
                return Ok(values);
            }
        }
    }
    bail!("PdhGetFormattedCounterArray: instances kept changing")
}

/// Every instance of a wildcard counter as (instance name, raw first value),
/// exactly as the provider reports it: for running totals that may be negative
/// and must be subtracted exactly (GPU engines' running time), which a formatted
/// double cannot do. Instances without a valid value are left out.
pub(crate) fn read_raw_array(counter: PDH_HCOUNTER) -> anyhow::Result<Vec<(String, i64)>> {
    // u64 for the items' alignment; the instance names follow the items.
    let mut buf: Vec<u64> = Vec::new();
    let mut count = 0u32;
    // The number of instances can grow between the calls; then ask again.
    for _ in 0..3 {
        let mut size = u32::try_from(buf.len() * size_of::<u64>()).context("buffer too large")?;
        let items = (!buf.is_empty()).then(|| buf.as_mut_ptr().cast::<PDH_RAW_COUNTER_ITEM_W>());
        // SAFETY: `counter` belongs to an open query; `items` is null (size 0) or
        // writable for `size` bytes; the others are valid out-pointers.
        let status = unsafe { PdhGetRawCounterArrayW(counter, &mut size, &mut count, items) };
        match status {
            PDH_MORE_DATA => buf.resize((size as usize).div_ceil(size_of::<u64>()), 0),
            _ if buf.is_empty() => {
                // Succeeding without a buffer means there are no instances.
                ok(status).context("PdhGetRawCounterArray")?;
                return Ok(Vec::new());
            }
            _ => {
                ok(status).context("PdhGetRawCounterArray")?;
                let items = buf.as_ptr().cast::<PDH_RAW_COUNTER_ITEM_W>();
                let mut values = Vec::with_capacity(count as usize);
                for i in 0..count as usize {
                    // SAFETY: PDH filled `count` items at the start of `buf`, which is
                    // aligned for them; each name points to a NUL-terminated string
                    // in `buf`, which is alive.
                    let item = unsafe { &*items.add(i) };
                    if is_valid(item.RawValue.CStatus) {
                        // SAFETY: as above.
                        let name = unsafe { item.szName.to_string() }.unwrap_or_default();
                        values.push((name, item.RawValue.FirstValue));
                    }
                }
                return Ok(values);
            }
        }
    }
    bail!("PdhGetRawCounterArray: instances kept changing")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_rate_glitches_through_context() {
        let glitch = || ok(PDH_CALC_NEGATIVE_DENOMINATOR).context("reading");
        assert!(is_rate_glitch(&glitch().unwrap_err()));
        let other = ok(PDH_MORE_DATA).context("reading").unwrap_err();
        assert!(!is_rate_glitch(&other));
        assert_eq!(
            format!("{:#}", glitch().unwrap_err()),
            "reading: PDH error 0x800007d6"
        );
    }
}
