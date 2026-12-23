//! Keeps what the user types when the app answers late.
//!
//! Studio's text fields are controlled: each input event goes to Rust, and the
//! render writes the value back to the field. Dioxus desktop applies that write
//! on the next animation frame. A character typed before the frame is gone when
//! the older value lands: 26 letters typed in one burst left 14.

/// Skips a write to a text field when it is the echo of an older input event.
///
/// Every input event records the value Rust is about to receive. A write that
/// matches a recorded value, while the field holds a newer one, is a late echo.
/// Any other write is the app's own and lands as before.
///
/// Two rules keep an app write from passing for an echo. After a click, Enter,
/// Tab, Escape or an arrow key every write lands, because each of those can
/// make the app set a field. The next input event ends that: Enter in the SQL
/// editor is typing too. A record also expires after one second.
///
/// The limit: an app write that equals a value typed in the last second is
/// skipped once. The field then shows the typed text until the next render
/// that writes it. Rust holds the right value all along.
pub const KEEP_TYPED: &str = r#"(() => {
  const TTL = 1000;
  const sent = new WeakMap();
  let typing = false;
  document.addEventListener('input', (e) => {
    const t = e.target;
    if (!(t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement)) return;
    const now = performance.now();
    const values = (sent.get(t) || []).filter((v) => now - v.at < TTL);
    values.push({ value: t.value, at: now });
    sent.set(t, values);
    typing = true;
  }, true);
  const stop = () => { typing = false; };
  document.addEventListener('pointerdown', stop, true);
  document.addEventListener('keydown', (e) => {
    if (!e.isComposing && /^(Enter|Tab|Escape|Arrow.*)$/.test(e.key)) stop();
  }, true);
  for (const proto of [HTMLInputElement.prototype, HTMLTextAreaElement.prototype]) {
    const native = Object.getOwnPropertyDescriptor(proto, 'value');
    Object.defineProperty(proto, 'value', {
      ...native,
      set(value) {
        const values = sent.get(this);
        if (typing && values && native.get.call(this) !== value) {
          const now = performance.now();
          const echo = values.findIndex((v) => v.value === value && now - v.at < TTL);
          if (echo !== -1) {
            values.splice(0, echo + 1);
            return;
          }
        }
        sent.delete(this);
        native.set.call(this, value);
      },
    });
  }
})();"#;

// macOS ships a JavaScript engine (`osascript -l JavaScript`), and CI runs on
// macOS, so the script itself runs here against a small stand-in for the page.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::KEEP_TYPED;
    use std::process::Command;

    const PAGE: &str = r#"
var clock = 0, handlers = {};
var performance = { now: () => clock };
class HTMLInputElement { get value() { return this.v || ''; } set value(x) { this.v = x; } }
class HTMLTextAreaElement { get value() { return this.v || ''; } set value(x) { this.v = x; } }
var document = { addEventListener: (name, f) => { (handlers[name] ||= []).push(f); } };
const fire = (name, e) => (handlers[name] || []).forEach((f) => f(e));
const type = (el, text) => { el.v = text; fire('input', { target: el }); };
const key = (k) => fire('keydown', { key: k });
"#;

    /// Runs `steps` on a page with the script loaded and returns its last value.
    fn run(steps: &str) -> String {
        let out = Command::new("osascript")
            .args(["-l", "JavaScript", "-e"])
            .arg(format!(
                "{PAGE}\n{KEEP_TYPED}\nconst f = new HTMLInputElement();\n{steps}"
            ))
            .output()
            .expect("osascript runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    #[test]
    fn a_late_echo_does_not_remove_newer_characters() {
        assert_eq!(
            run("type(f,'a'); type(f,'ab'); f.value='a'; type(f,'abc'); f.value='ab'; f.value"),
            "abc"
        );
        let area = "const t = new HTMLTextAreaElement(); type(t,'a'); type(t,'ab');";
        assert_eq!(run(&format!("{area} t.value='a'; t.value")), "ab");
    }

    #[test]
    fn a_write_by_the_app_still_lands() {
        // A correction, a clear, and a value the user never typed.
        assert_eq!(run("type(f,'AB'); f.value='ab'; f.value"), "ab");
        assert_eq!(run("type(f,'a'); f.value=''; f.value"), "");
        assert_eq!(run("f.value='loaded'; f.value"), "loaded");
    }

    #[test]
    fn a_clear_after_enter_lands_even_when_the_field_was_empty_a_moment_ago() {
        assert_eq!(
            run("type(f,''); type(f,'a'); key('Enter'); f.value=''; 'v=' + f.value"),
            "v="
        );
    }

    #[test]
    fn enter_in_an_editor_keeps_the_new_line() {
        assert_eq!(
            run("type(f,'a'); key('Enter'); type(f,'a|b'); f.value='a'; f.value"),
            "a|b"
        );
    }

    #[test]
    fn a_record_expires() {
        assert_eq!(
            run("type(f,'a'); type(f,'ab'); clock=1000; f.value='a'; f.value"),
            "a"
        );
    }
}
