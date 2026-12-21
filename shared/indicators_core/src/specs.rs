//! Kept for backwards-compatibility; no central list is required anymore.
//!
//! - Each indicator file:
//
//!   * asserts its own compile-time contracts (spec + UI + params).
//!   * self-registers a descriptor via `inventory`.
//!
//! - Use `crate::descriptors()` to fetch the full catalog at runtime.
//
//! If you still want a crate-wide compile-time check, add unit tests here.

#[cfg(test)]
mod tests {
    use super::super::descriptors;

    #[test]
    fn at_least_one_indicator_registered() {
        // Sanity: inventory worked and we linked correctly.
        let all = descriptors();
        assert!(!all.is_empty(), "no indicators registered via inventory");
    }
}