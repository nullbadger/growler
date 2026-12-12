use growler_macros::GrowlType;

#[derive(GrowlType)]
enum State {
    #[growl(bounded = 2)]
    Ready,
}

fn main() {}
