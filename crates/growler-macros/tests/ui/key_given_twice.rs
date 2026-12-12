use growler_macros::object;

struct Desk;

#[object]
impl Desk {
    #[growl(mutate)]
    #[growl(mutate)]
    async fn close(&self) -> bool {
        true
    }
}

fn main() {}
