//! Reading terminal events, with pastes recognised even where the terminal doesn't mark them.
//!
//! On Windows a paste arrives as key presses, which would run as commands. Its keys come all at
//! once though, faster than anyone types or a held key repeats.

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use std::time::Duration;

/// Keys further apart than this are typed one by one.
const BURST_GAP: Duration = Duration::from_millis(5);
/// Fewer characters than this may be a fast typist, or a hiccup that held some keys back.
const MIN_PASTE: usize = 3;

/// Wait up to `timeout` for an event, and collect the rest of the burst if it's a key.
pub fn read(timeout: Duration) -> std::io::Result<Vec<Event>> {
    let mut events = Vec::new();
    if event::poll(timeout)? {
        events.push(event::read()?);
        while let Some(Event::Key(_)) = events.last()
            && event::poll(BURST_GAP)?
        {
            events.push(event::read()?);
        }
    }
    Ok(merge_pastes(events))
}

/// Replace each run of text key presses long enough to be a paste with an `Event::Paste`.
fn merge_pastes(events: Vec<Event>) -> Vec<Event> {
    let mut out = Vec::new();
    let mut run = Vec::new();
    let mut text = String::new();
    for ev in events {
        if let Event::Key(key) = &ev
            && key.kind == KeyEventKind::Release
        {
            continue;
        }
        if let Some(c) = typed_char(&ev) {
            text.push(c);
            run.push(ev);
        } else {
            flush(&mut run, &mut text, &mut out);
            out.push(ev);
        }
    }
    flush(&mut run, &mut text, &mut out);
    out
}

fn flush(run: &mut Vec<Event>, text: &mut String, out: &mut Vec<Event>) {
    // The same key over and over is one being held down.
    let mut chars = text.chars();
    let first = chars.next();
    let held = chars.all(|c| Some(c) == first);
    if run.len() >= MIN_PASTE && !held {
        run.clear();
        out.push(Event::Paste(std::mem::take(text)));
    } else {
        out.append(run);
        text.clear();
    }
}

/// The character a key press stands for in a paste.
fn typed_char(ev: &Event) -> Option<char> {
    let Event::Key(key) = ev else { return None };
    let modifiers = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT);
    // Windows reports AltGr, which types characters such as @, as both.
    let plain = modifiers.is_empty() || modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT;
    match key.code {
        KeyCode::Char(c) if plain => Some(c),
        KeyCode::Enter if plain => Some('\n'),
        KeyCode::Tab if plain => Some('\t'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn keys(text: &str) -> Vec<Event> {
        text.chars()
            .map(|c| match c {
                '\n' => key(KeyCode::Enter, KeyModifiers::NONE),
                c if c.is_uppercase() => key(KeyCode::Char(c), KeyModifiers::SHIFT),
                c => key(KeyCode::Char(c), KeyModifiers::NONE),
            })
            .collect()
    }

    #[test]
    fn a_burst_of_text_is_a_paste() {
        assert_eq!(
            merge_pastes(keys("Cfoo\n")),
            [Event::Paste("Cfoo\n".into())]
        );

        // Windows also reports each key's release.
        let released = keys("dyD").into_iter().flat_map(|ev| {
            let mut release = ev.clone();
            if let Event::Key(k) = &mut release {
                k.kind = KeyEventKind::Release;
            }
            [ev, release]
        });
        assert_eq!(
            merge_pastes(released.collect()),
            [Event::Paste("dyD".into())]
        );

        let mut at = keys("me");
        at.push(key(
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ));
        assert_eq!(merge_pastes(at), [Event::Paste("me@".into())]);
    }

    #[test]
    fn typed_and_held_keys_stay_keys() {
        for typed in ["d", "j\n", "jjjjjj"] {
            assert_eq!(merge_pastes(keys(typed)), keys(typed), "{typed}");
        }
        let mut arrows = keys("ab");
        arrows.push(key(KeyCode::Down, KeyModifiers::NONE));
        arrows.push(key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        arrows.extend(keys("cd"));
        assert_eq!(merge_pastes(arrows.clone()), arrows);
    }
}
