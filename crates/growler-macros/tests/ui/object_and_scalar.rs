use growler_macros::GrowlType;

#[derive(GrowlType)]
#[growl(object)]
#[growl(scalar)]
struct Id(String);

fn main() {}
