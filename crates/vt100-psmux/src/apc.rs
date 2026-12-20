//! APC strings, `ESC _ ... ST`, which tmux takes as a pane title
//! (`input_exit_apc`, input.c:2793-2810 at tag 3.8) the way it takes OSC 0
//! and OSC 2. vte reads an APC and drops it without a call to its performer,
//! so the parser follows the bytes it hands vte with this and ends each call
//! at the byte that ends an APC, where the string is dispatched. Titles from
//! APC and OSC then land in the order the program wrote them.
//!
//! The rules are tmux's (input.c:731-740, 368-371 and 1282-1301):
//! - `ESC _` opens it. vte treats ESC the same from any state, so `ESC _`
//!   inside another string opens one too.
//! - ESC, CAN or SUB ends it. tmux runs its exit handler on any change of
//!   state, so an ESC ends it whatever follows, and the following byte is
//!   read as usual (`ESC _ a ESC _ b ESC \` holds two).
//! - C0 controls inside it are dropped and do not end it, BEL included.
//! - A string longer than `input-buffer-size` is dropped whole.
//!
//! A C0 control between ESC and `_` (`ESC LF _`), which tmux and vte both
//! still read as an APC, is not followed here: `ESC _` is found with one
//! substring search per call, which keeps output with no APC at the cost of
//! that search.

const ESC: u8 = 0x1b;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum State {
    /// Outside an APC.
    #[default]
    Ground,
    /// The last byte was an ESC outside an APC (or the ESC that ended one).
    Esc,
    /// Inside an APC.
    Inside,
}

#[derive(Default, Debug)]
pub struct Apc {
    state: State,
    body: Vec<u8>,
    discard: bool,
}

/// Where in `bytes`, read from `state`, the first APC ends: the index just
/// past the ESC, CAN or SUB that ends it. `None` when none ends there.
fn end_from(mut state: State, bytes: &[u8]) -> Option<usize> {
    let mut i = 0;
    loop {
        match state {
            State::Ground | State::Esc => {
                let rest = &bytes[i..];
                let open = if state == State::Esc && rest.first() == Some(&b'_') {
                    Some(1)
                } else {
                    memchr::memmem::find(rest, b"\x1b_").map(|p| p + 2)
                };
                i += open?;
                state = State::Inside;
            }
            State::Inside => {
                return memchr::memchr3(ESC, CAN, SUB, &bytes[i..]).map(|p| i + p + 1);
            }
        }
    }
}

impl Apc {
    /// The index in `bytes` just past the byte that ends an APC, if one
    /// ends there, without moving on.
    pub fn end(&self, bytes: &[u8]) -> Option<usize> {
        end_from(self.state, bytes)
    }

    /// Move on over `bytes`, which vte has read. They hold at most one APC
    /// end, as the last byte (see [`Apc::end`]). Returns the string when
    /// they end one that was not dropped.
    pub fn read(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let &last = bytes.last()?;
        if self.state != State::Inside {
            let open = if self.state == State::Esc && bytes[0] == b'_' {
                Some(1)
            } else {
                memchr::memmem::rfind(bytes, b"\x1b_").map(|p| p + 2)
            };
            let Some(open) = open else {
                self.state = if last == ESC { State::Esc } else { State::Ground };
                return None;
            };
            self.state = State::Inside;
            self.body.clear();
            self.discard = false;
            return self.read_inside(&bytes[open..]);
        }
        self.read_inside(bytes)
    }

    fn read_inside(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let (data, end) = match bytes.last() {
            Some(&b @ (ESC | CAN | SUB)) => (&bytes[..bytes.len() - 1], Some(b)),
            _ => (bytes, None),
        };
        if !self.discard {
            let limit = crate::perform::input_buffer_size();
            for &b in data {
                // input.c:734-736: C0 controls other than CAN, SUB and ESC
                // are dropped.
                if b < 0x20 {
                    continue;
                }
                if self.body.len() + 1 >= limit {
                    self.discard = true;
                    self.body = Vec::new();
                    break;
                }
                self.body.push(b);
            }
        }
        let end = end?;
        self.state = if end == ESC { State::Esc } else { State::Ground };
        let body = std::mem::take(&mut self.body);
        (!std::mem::take(&mut self.discard)).then_some(body)
    }
}
