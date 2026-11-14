//! Desktop launcher (Android enters through `twang_thang::android_main`).

#[cfg(not(target_os = "android"))]
fn main() {
    std::process::exit(twang_thang::run_desktop());
}

#[cfg(target_os = "android")]
fn main() {}
