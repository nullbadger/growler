use growler::GrowlType;

#[derive(GrowlType)]
struct Label {
    #[growl(key)]
    id: i64,
}

fn main() {}
