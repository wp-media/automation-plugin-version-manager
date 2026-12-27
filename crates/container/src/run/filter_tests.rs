//! What is compiled in as text, on every system: the filter that every command
//! in a container runs under, and process 1.

use super::KEEPER;

/// Makes the filter, line by line.
const BASE: &str = include_str!("../image/recipe/base.sh");

/// Architectures as the kernel names them (`AUDIT_ARCH_*`).
const ARM64: u32 = 0xC000_00B7;
/// See [`ARM64`].
const X86_64: u32 = 0xC000_003E;

/// The filter's answers (`SECCOMP_RET_*`): go on, `EPERM`, `ENOSYS`.
const ALLOW: u32 = 0x7FFF_0000;
/// See [`ALLOW`].
const NOT_PERMITTED: u32 = 0x0005_0001;
/// See [`ALLOW`].
const NO_SUCH_CALL: u32 = 0x0005_0026;

/// One instruction: what to do, where to go on if so and if not, a number.
type Instruction = (u16, u8, u8, u32);

/// The filter as `printf` writes it.
fn filter() -> Vec<Instruction> {
    let lines = BASE
        .lines()
        .filter_map(|line| line.trim().strip_prefix("printf '\\"));
    lines
        .map(|line| {
            let (octal, _) = line.split_once('\'').expect("the end of the text");
            let bytes: Vec<u8> = octal
                .split('\\')
                .map(|byte| u8::from_str_radix(byte, 8).expect("a byte"))
                .collect();
            let bytes: [u8; 8] = bytes.try_into().expect("8 bytes");
            let [a, b, yes, no, k @ ..] = bytes;
            (u16::from_le_bytes([a, b]), yes, no, u32::from_le_bytes(k))
        })
        .collect()
}

/// What the kernel would answer: a machine for the five instructions used.
fn answer(architecture: u32, call: u32, first_argument: u64) -> u32 {
    let (filter, mut at, mut loaded) = (filter(), 0, 0);
    loop {
        let (code, yes, no, k) = filter[at];
        let holds = match code {
            // Load a part of `struct seccomp_data`
            0x20 => {
                loaded = match k {
                    0 => call,
                    4 => architecture,
                    16 => (first_argument & 0xFFFF_FFFF) as u32,
                    _ => panic!("nothing is there: {k}"),
                };
                false
            }
            0x15 => loaded == k,
            0x35 => loaded >= k,
            0x45 => loaded & k != 0,
            0x06 => return k,
            _ => panic!("an unknown instruction: {code:#x}"),
        };
        let skip = if holds { yes } else { no };
        at += 1 + usize::from(skip);
    }
}

#[test]
fn a_user_namespace_cannot_be_made_and_nothing_else_is_forbidden() {
    /// `CLONE_NEWUSER`.
    const USER: u64 = 0x1000_0000;
    // What `fork` and threads ask for, and all other namespaces
    let others: [u64; 4] = [0, 17, 0x003D_0F00, 0x6E02_0000];
    for (architecture, clone, unshare, harmless) in [
        (X86_64, 56, 272, [0, 57, 59, 220, 97]),
        (ARM64, 220, 97, [0, 63, 221, 56, 272]),
    ] {
        for call in [clone, unshare] {
            assert_eq!(answer(architecture, call, USER), NOT_PERMITTED);
            assert_eq!(answer(architecture, call, USER | 17), NOT_PERMITTED);
            assert_eq!(answer(architecture, call, 1 << 40 | USER), NOT_PERMITTED);
            for flags in others {
                assert_eq!(answer(architecture, call, flags), ALLOW, "{flags:#x}");
            }
        }
        // `clone3` has its flags in memory, where a filter cannot look
        assert_eq!(answer(architecture, 435, 0), NO_SUCH_CALL);
        for call in harmless {
            assert_eq!(answer(architecture, call, USER), ALLOW, "{call}");
        }
    }
}

#[test]
fn other_ways_to_call_the_kernel_are_closed() {
    // x32 on x86_64, 32-bit x86 and arm: the same calls with other numbers
    assert_eq!(answer(X86_64, 0x4000_0000 | 272, 0), NO_SUCH_CALL);
    for architecture in [0x4000_0003, 0x4000_0028, 0] {
        assert_eq!(answer(architecture, 310, 0), NO_SUCH_CALL);
    }
}

#[test]
fn process_1_has_no_windows_line_ends() {
    assert!(!KEEPER.contains('\r'));
}
