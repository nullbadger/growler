/// Protocol budgets. The schema checker uses `slice_max` for `@bounded`.
/// The selection checker uses the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub request_bytes: usize,
    pub response_bytes: usize,
    pub cbor_depth: u32,
    pub selection_depth: u32,
    pub selection_nodes: u32,
    pub slice_max: u32,
    pub cost: u32,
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
    pub fn new() -> Self {
        Self::default()
    }
}
