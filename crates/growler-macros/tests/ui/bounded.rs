use growler_macros::object;

struct Desk;

#[object]
impl Desk {
    #[growl(bounded)]
    async fn rows(&self) -> Vec<i64> {
        Vec::new()
    }
}

fn main() {}
