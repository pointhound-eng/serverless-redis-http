/// Translate one validated AR* request into a single operation so that pipeline
/// slots, transaction boundaries and key expiration survive emulation.
pub fn translate(mut args: Vec<String>) -> Vec<String> {
    if args.len() < 2 {
        return args;
    }
    args.swap(0, 1);
    args.splice(
        ..0,
        ["EVAL".into(), include_str!("arrays.lua").into(), "1".into()],
    );
    args
}
