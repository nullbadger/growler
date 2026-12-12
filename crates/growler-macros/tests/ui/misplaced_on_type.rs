use growler_macros::GrowlType;

#[derive(GrowlType)]
#[growl(key)]
struct Label {
    text: String,
}

fn main() {}
