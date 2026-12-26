use super::{first_that_opens, Unopened};
use std::{cell::Cell, path::Path};

#[test]
fn invalid_models_do_not_retry_at_lower_optimization_levels() {
    let calls = Cell::new(0);
    let result = first_that_opens::<()>(Path::new("bad.onnx"), 0, Path::new(""), &|_| {
        calls.set(calls.get() + 1);
        Err(Unopened::Other("invalid graph".into()))
    });
    assert_eq!(calls.get(), 1);
    assert_eq!(result.unwrap_err(), "bad.onnx: invalid graph");
}
