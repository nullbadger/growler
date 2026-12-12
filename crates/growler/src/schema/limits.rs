/// Protocol budgets. The schema checker uses `slice_max` for `@bounded`.
/// The selection checker uses the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest request body, after decompression. Default 256 KiB.
    pub request_bytes: usize,
    /// Largest response or live snapshot. A slot that does not fit is `too_large`. Default 8 MiB.
    pub response_bytes: usize,
    /// Deepest nesting of a request. Default 32.
    pub cbor_depth: u32,
    /// Deepest nesting of a selection. Default 16.
    pub selection_depth: u32,
    /// Most selection keys in one request. Default 256.
    pub selection_nodes: u32,
    /// Longest `$slice`, and the largest `@bounded`. Default 100.
    pub slice_max: u32,
    /// Highest static cost of a selection: the upper bound on resolver calls. Default 1000.
    pub cost: u32,
    /// Highest static cost of a live selection. Default 8.
    pub live_cost: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            request_bytes: 256 * 1024,
            response_bytes: 8 * 1024 * 1024,
            cbor_depth: 32,
            selection_depth: 16,
            selection_nodes: 256,
            slice_max: 100,
            cost: 1000,
            live_cost: 8,
        }
    }
}

impl Limits {
    /// The defaults.
    pub fn new() -> Self {
        Self::default()
    }
}
