fn main() {
    // Recompile when the build-time Breez partner certificate environment
    // variable changes (populated from gitignored `.env.local` in dev or
    // GitHub Actions secrets in release builds; unset in PR CI & playstore).
    println!("cargo:rerun-if-env-changed=BREEZ_API_KEY");
}
