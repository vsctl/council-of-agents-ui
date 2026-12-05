//! Councillor names: a round-robin through the alphabet.
//!
//! The council draws a random starting letter once per session (a reset draws
//! a new one). Agents are then named in slot order, each on the NEXT letter of
//! the alphabet, looping: start `Z` → `A` → `B` → … → `Z` → `A` → `B` …, so a
//! 28-agent council reads `zelda, althea, boris, …, zayne, alice, bob`.
//!
//! The LLM invents each name (it already gets one identity call per agent);
//! the letter is the constraint, and uniqueness is enforced here, not by the
//! model.

use rand::Rng;

/// Draw the session's starting letter. Called once per session: at first boot
/// and on every `/api/reset` (a fresh start letter makes a reset feel like a
/// new council).
pub fn random_start() -> u32 {
    rand::rng().random_range(0..26)
}

/// The letter index (0=A) for a given agent's draw number, counting from the
/// session's start: `draw 0` → start, `draw 1` → start+1, … wrapping mod 26.
#[inline]
pub fn letter_for(start: u32, draw: u32) -> u32 {
    (start + draw) % 26
}

/// The letter (as a character, lowercase) for a draw.
#[inline]
pub fn letter_char(letter: u32) -> char {
    (b'a' + (letter % 26) as u8) as char
}

/// True when `name` starts with `letter` (case-insensitive).
pub fn starts_with_letter(name: &str, letter: u32) -> bool {
    match name.chars().next() {
        Some(c) => c.to_ascii_lowercase() == letter_char(letter),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_robin_walks_the_alphabet() {
        // start Z (25): draws walk Z, A, B, C, … wrapping.
        assert_eq!(letter_for(25, 0), 25);
        assert_eq!(letter_for(25, 1), 0);
        assert_eq!(letter_for(25, 2), 1);
        assert_eq!(letter_for(25, 26), 25);
        assert_eq!(letter_for(0, 0), 0);
        assert_eq!(letter_for(0, 25), 25);
        assert_eq!(letter_for(5, 3), 8);
    }

    #[test]
    fn letter_char_is_lowercase_a_to_z() {
        assert_eq!(letter_char(0), 'a');
        assert_eq!(letter_char(25), 'z');
        assert_eq!(letter_char(26), 'a'); // wraps
    }

    #[test]
    fn starts_with_letter_case_insensitive() {
        assert!(starts_with_letter("Zelda", 25));
        assert!(starts_with_letter("zara", 25));
        assert!(!starts_with_letter("alice", 25));
        assert!(!starts_with_letter("", 0));
    }
}
