//! `apvm wp`: plugins on the inventory's sites (plan §5.3). P5.1 adds the
//! progress renderer the commands share; the commands come with P5.2.
#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "`apvm wp list` (P5.2) is the renderer's first user"
    )
)]
#![cfg_attr(
    test,
    allow(dead_code, reason = "the real-stderr constructor has no test")
)]

pub mod render;
