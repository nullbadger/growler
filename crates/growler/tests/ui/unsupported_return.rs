use std::collections::HashMap;

use growler::{object, GrowlType};

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[object(root)]
impl Root {
    async fn tags(&self) -> HashMap<String, String> {
        HashMap::new()
    }
}

fn main() {}
