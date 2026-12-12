use growler_macros::GrowlType;

#[derive(GrowlType)]
struct Label {
    #[growl(mutate)]
    text: String,
}

fn main() {}
