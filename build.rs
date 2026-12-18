//! Embarque l'icône, le manifest (DPI PerMonitorV2, asInvoker) et les infos de
//! version dans l'exe. Sans compilateur de ressources (rc.exe / windres),
//! on continue sans : l'app fonctionne, avec l'icône Windows par défaut.

fn main() {
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    println!("cargo:rerun-if-changed=res/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if let Err(e) = embed_resource::compile("res/app.rc", embed_resource::NONE).manifest_optional() {
        println!("cargo:warning=ressources Windows non embarquées ({e}) : icône par défaut");
    }
}
