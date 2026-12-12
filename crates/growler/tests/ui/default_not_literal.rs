use growler::{object, GrowlType};

const PAGE: i64 = 8;

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[object(root)]
impl Root {
    async fn rows(&self, #[growl(default = PAGE)] limit: i64) -> i64 {
        limit
    }
}

fn main() {}
