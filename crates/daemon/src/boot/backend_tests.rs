use super::*;
#[test]
fn backend_is_explicit_and_exclusive() {
    let args =
        Args::try_parse_from(["openaped", "--backend", "zlg", "--channel", "zlg:1"]).unwrap();
    assert_eq!(args.backend, Some(openape_assembly::backend::Backend::Zlg));
    assert!(Args::try_parse_from(["openaped", "--backend", "unknown"]).is_err());
    assert!(Args::try_parse_from(["openaped", "--backend", "zlg", "--replay", "x"]).is_err());
}
