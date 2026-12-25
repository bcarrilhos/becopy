//! Põe o ícone e o manifesto no executável da janela. Só faz algo ao compilar para Windows.

fn main() {
    println!("cargo:rerun-if-changed=assets");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for("assets/becopy-gui.rc", ["becopy-gui"], embed_resource::NONE)
            .manifest_required()
            .expect("não foi possível compilar assets/becopy-gui.rc");
    }
}
