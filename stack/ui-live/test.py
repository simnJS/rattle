# Copyright 2026 Open Rattle contributors
# SPDX-License-Identifier: Apache-2.0
"""Run live.js in Chrome against a real ui-live server: a form's fields."""

from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "ui-web"))
from test import browser  # noqa: E402

# (folder, crate name), each built on the ones before it.
CRATES = [("ui", "ui"), ("ui-state", "ui_state"), ("json", "json"), ("ui-web", "ui_web"), ("http", "http"),
          ("ws", "ws"), ("runtime", "runtime"), ("server", "server"), ("client", "client"), ("ui-live", "ui_live")]

PAGE = """<!doctype html><meta charset="utf-8"><main></main>
<script type="module">
import {connect} from "./live.js";
// Count the frames, and look at the page after live.js has applied each.
let frames = 0, after = () => {};
window.WebSocket = class extends WebSocket {
    set onmessage(receive) {
        super.onmessage = message => {
            receive(message);
            frames++;
            after();
        };
    }
};
const host = document.querySelector("main");
const field = name => host.querySelector(`[name="${name}"]`);
const shown = () => host.querySelector("output")?.textContent;
function check(ok, message) {
    if (!ok) throw new Error(message + "; the server shows " + JSON.stringify(shown()));
}
// Each answer comes over the socket: wait for the view to say so.
async function until(ok, what) {
    for (let i = 0; i < 500 && !ok(); i++) await new Promise(done => setTimeout(done, 10));
    check(ok(), "timed out: " + what);
}
function type(name, value) {
    field(name).value = value;
    field(name).dispatchEvent(new Event("input", {bubbles: true}));
}
let result;
try {
    connect(host, `ws://${location.host}/live`);
    await until(() => shown() === "alerts=false name= locked=false", "the first view");
    // A checkbox sends its state, as ui-web does, not its value ("on").
    field("alerts").click();
    await until(() => shown().includes("alerts=true"), "a checked box reaches the server");
    check(field("alerts").checked, "the box stays checked");
    field("alerts").click();
    await until(() => shown().includes("alerts=false"), "an unchecked box reaches the server");
    check(!field("alerts").checked, "the box stays unchecked");
    // A refused edit leaves no patch. After its answer, the box shows the
    // server's view again. The name's answer comes after the box's.
    field("locked").click();
    type("name", "Ada");
    await until(() => shown().includes("name=Ada"), "the name reaches the server");
    check(!field("locked").checked && shown().includes("locked=false"), "a refused box goes back to the server's view");
    check(field("name").value === "Ada", "an accepted edit stays");
    // While a newer click of the box waits to be sent, an answer leaves it alone.
    const sent = frames;
    let first;
    after = () => first ??= field("locked").checked;
    for (let i = 0; i < 3; i++) field("locked").click();
    await until(() => frames === sent + 3, "three answers");
    check(first === true, "the first answer left the box as the last click did");
    check(!field("locked").checked, "the last answer shows the server's view");
    // A draft typed while an event is in flight is not reset by its answer.
    type("name", "Ad");
    type("name", "Adam");
    await until(() => shown().includes("name=Adam"), "the last draft reaches the server");
    check(field("name").value === "Adam", "the last draft stays");
    result = "passed";
} catch (error) {
    result = error.stack;
}
await fetch("/result", {method: "POST", body: result});
</script>"""


def build(directory):
    flags = ["rustc", "--edition=2024", "-Dwarnings", "-L", str(directory)]
    for folder, name in CRATES:
        target = directory / f"lib{name}.rlib"
        subprocess.run([*flags, "--crate-type=rlib", "--crate-name", name, HERE.parent / folder / "src/lib.rs",
                        "-o", target], check=True)
        flags.extend(["--extern", f"{name}={target}"])
    server = directory / "form"
    subprocess.run([*flags, HERE / "examples/form.rs", "-o", server], check=True)
    return server


def run(directory):
    server = build(directory)
    page = directory / "index.html"
    page.write_text(PAGE, encoding="utf-8")
    # The page waits for the socket in real time, so it posts its result to
    # the server rather than leaving it for --dump-dom.
    with subprocess.Popen([server, page], stdout=subprocess.PIPE, text=True) as process:
        url = process.stdout.readline().strip()
        chrome = subprocess.Popen([browser(), "--headless", "--no-first-run", "--disable-background-networking",
                                   f"--user-data-dir={directory / 'profile'}", url],
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        lines = queue.Queue()
        threading.Thread(target=lambda: lines.put(process.stdout.readline()), daemon=True).start()
        try:
            result = lines.get(timeout=60).strip()
        except queue.Empty:
            result = "no result within 60 seconds"
        finally:
            chrome.kill()
            chrome.wait()
            process.kill()
    if result != "passed":
        raise SystemExit(result)
    print("live form: checkboxes, a refused edit and drafts in flight passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as work:
        run(Path(work))
