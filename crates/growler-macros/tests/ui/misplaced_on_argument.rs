use growler_macros::object;

struct Desk;

#[object]
impl Desk {
    async fn rows(&self, #[growl(mutate)] limit: i64) -> i64 {
        limit
    }
}

fn main() {}
