use growler::{object, GrowlType};

#[derive(GrowlType)]
#[growl(object)]
struct Desk;

#[object(name = "Counter")]
impl Desk {
    async fn ping(&self) -> bool {
        true
    }
}

fn main() {}
