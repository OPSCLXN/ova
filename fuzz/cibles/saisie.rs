//! Whatever the terminal sends is understood, and in the same way however it is cut.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ova_term::caps::parse_probe;
use ova_term::Parser;

fuzz_target!(|data: &[u8]| {
    let Some((step, data)) = data.split_first() else {
        return;
    };
    let read = |step: usize| {
        let (mut parser, mut events) = (Parser::new(), Vec::new());
        for piece in data.chunks(step.max(1)) {
            parser.feed(piece, &mut events);
            let _ = parser.patience();
        }
        parser.flush(&mut events);
        events
    };
    assert_eq!(read(usize::MAX), read(usize::from(*step)));
    let _ = parse_probe(data);
});
