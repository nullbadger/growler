use growler_macros::object;

struct Desk;

#[object]
impl Desk {
    #[growl(mutat)]
    async fn file(&self) -> bool {
        true
    }
}

fn main() {}
