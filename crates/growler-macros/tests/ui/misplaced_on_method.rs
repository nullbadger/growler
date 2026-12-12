use growler_macros::object;

struct Desk;

#[object]
impl Desk {
    #[growl(key)]
    async fn id(&self) -> i64 {
        1
    }
}

fn main() {}
