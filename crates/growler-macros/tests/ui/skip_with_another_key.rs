use growler_macros::GrowlType;

#[derive(GrowlType)]
struct Label {
    #[growl(skip, name = "hidden")]
    text: String,
}

fn main() {}
