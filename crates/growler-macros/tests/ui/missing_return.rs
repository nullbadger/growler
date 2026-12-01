use growler_macros::object;

struct Desk;

#[object]
impl Desk {
    async fn ping(&self) {}
}

fn main() {}
