//! Runs the async code of host tests.

use std::pin::pin;
use std::task::{Context, Poll, Waker};

/// The output of `future`. The futures of the test providers are always
/// ready, so one poll is a complete executor.
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => unreachable!("test futures never pend"),
    }
}
