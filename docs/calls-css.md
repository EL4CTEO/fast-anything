# Replaying responsive CSS with a local browser

The [CSS example](../examples/v4-css/) measures two train departure cards in headless Chrome or Chromium. It uses `playwright-core` as a development dependency and an existing browser executable. The fixture, CSS and viewport cases are local. Each driver process starts with a temporary browser profile, opens an offline page with scripts disabled and closes the browser when the batch finishes.

## Run the example

From `examples/v4-css`, install the example’s development dependency once. Set `CHROME_PATH` to the absolute path of your installed browser. For example, on Windows use PowerShell.

```powershell
npm install --ignore-scripts --no-audit --no-fund
$env:CHROME_PATH = 'C:\Program Files\Google\Chrome\Application\chrome.exe'
node check.mjs --test
fast scan --calls --focus results.css::results
```

On Linux, set `export CHROME_PATH=/usr/bin/chromium` if that is where the executable is installed. On macOS, a typical setting is `export CHROME_PATH='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'`. Run the same npm, Node and Fast Anything commands in that shell.

## What verification checks

The normal workload prints one desktop layout. The trusted driver uses four explicit viewport pairs in `fast-replay.json`. It checks each pair again in reverse order during replay.

| Width × height in CSS pixels | Expected layout                                    |
| ---------------------------- | -------------------------------------------------- |
| 1280 × 800                   | Two 606px cards on one row                         |
| 641 × 900                    | Two 286.5px cards immediately above the breakpoint |
| 640 × 900                    | Two 608px cards stacked at the breakpoint          |
| 390 × 844                    | Two 358px cards stacked on a phone                 |

The driver compares computed grid tracks, display, spacing, time text color, horizontal overflow and card positions and sizes. It returns these measurements with the unchanged viewport arguments. Changing `max-width: 640px` to `max-width: 639px` leaves the desktop workload unchanged but moves the second card to the wrong row at 640px. Verification rejects that edit on the third supplied case before timing.

The elapsed time includes Node and browser startup, document setup and layout. Browser startup can dominate this small example. For performance experiments, put a representative batch of real layout work in the timed command and keep the browser open for that batch. The measured properties cover this fixture only. Add cases for other states and properties that matter to your application.

After building Fast Anything, run `node --test tests/v4-css.test.mjs` from the repository root to reproduce the measurements and rejection. Browser tests skip when the executable or development dependency is unavailable.
