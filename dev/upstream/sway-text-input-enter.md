# sway: a text input made while its surface has the focus is never entered

Not filed. Found 2026-12-02 with sway 1.12 while getting fcitx5 with Mozc to compose in a headless
sway.

## What happens

sway sends `zwp_text_input_v3.enter` only from `sway_input_method_relay_set_focus`, that is when
keyboard focus moves. `relay_handle_text_input` (`sway/input/text_input.c`), which runs when a
client creates a text input, registers it and sends nothing, even when the seat's keyboard focus is
already on that client's surface. A client enables its text input on `enter`, so this one never asks
for an input method, and the input method is never activated.

winit 0.30 creates the text input when the seat first gets a keyboard. A window that is mapped and
focused before the seat has any keyboard, then, never composes until its focus moves away and back.
On a desktop the keyboard is there first, so this shows only on a seat that gets its first keyboard
later: a headless sway with `WLR_LIBINPUT_NO_DEVICES=1`, where the first keyboard is a test's
virtual one, or a tablet whose keyboard is attached later.

## Reproduction

In a headless sway (`WLR_BACKENDS=headless`, `WLR_LIBINPUT_NO_DEVICES=1`) with
`fcitx5 --enable=wayland,waylandim,mozc,keyboard` running:

1. Start `record-keys` (`crates/window/examples`), wait until it shows, then start `inject-keys`
   (its virtual keyboard is the seat's first). `WAYLAND_DEBUG=1` on the client shows
   `get_text_input` right after `wl_seat.capabilities(2)` and `wl_keyboard.enter`, and then neither
   `zwp_text_input_v3.enter` nor `enable`. fcitx5 gets no `activate`. Typed keys arrive as plain keys.
2. Start `inject-keys` first, then `record-keys`: `get_text_input` comes before the keyboard's
   `enter`, sway sends `zwp_text_input_v3.enter`, winit sends `enable`, and Mozc composes
   (`Preedit("にほん")`, `Preedit("日本")`, `Commit("日本")`).

The fix in sway would be for `relay_handle_text_input` to send `enter` (when an input method is
connected) if the seat's focused surface belongs to the new text input's client, as
`relay_handle_input_method` already does for text inputs that wait for an input method.

`scripts/record-key-fixtures` and the IME captures start the virtual keyboard first.
