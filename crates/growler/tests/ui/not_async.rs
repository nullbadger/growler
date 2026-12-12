use growler::{object, GrowlType};

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[object(root)]
impl Root {
    fn ping(&self) -> bool {
        true
    }
}

fn main() {}
