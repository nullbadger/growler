use growler::{object, GrowlType};

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[object(root)]
impl Root {
    async fn page(&self, offset: usize) -> i64 {
        offset as i64
    }
}

fn main() {}
