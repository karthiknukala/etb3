fn main() {
    #[cfg(feature = "federation")]
    {
        println!("cargo:rerun-if-changed=proto/node.proto");
        tonic_prost_build::compile_protos("proto/node.proto").expect("compile node protocol");
    }
}
