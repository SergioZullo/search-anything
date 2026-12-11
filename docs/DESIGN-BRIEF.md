# Design brief: logo, look and name

For a design session (Claude Design or a person). Paste this whole file in, with a few screenshots of the app.

## What the app is

A Mac app that finds files and code by what they mean, not only by their names. You press a shortcut, type what
you remember ("the invoice from the plumber", "where do we cancel an order"), and it shows the files and the exact
place inside them, with a preview. Everything happens on the computer: no account, no cloud, no telemetry. Code
folders get their own search that understands classes and methods.

Who it is for: people with a lot of documents and code on one Mac who no longer remember where things are. Developers
first (C#, TypeScript, Python, Rust), then anyone with years of PDFs, notes and photos.

What it must feel like: quiet, quick, trustworthy. It runs in the background all day and must never feel heavy. It is
a tool you summon and dismiss, like Spotlight or Raycast, not an app you sit in.

## Where it shows up

- **Menu bar icon**: always visible, small, monochrome (a template image macOS tints for light and dark menu bars).
  Today it is the app icon shrunk down, which doesn't work at 16 pt.
- **Search panel**: a floating window opened with a shortcut (⌘⇧Space). A query field, a list of results grouped by
  kind (documents, pictures, code), and a preview on the right: text with the matching lines marked, code with syntax
  colours, pictures.
- **Settings**: a window with tabs (General, Folders, Filters, Code, Storage). Folders lists what is searched and how
  far indexing has got.
- **First run**: a few pages: welcome, choose folders, choose code folders, the shortcut, ready.
- **App icon**: in Finder, Applications, the login items list, System Settings' privacy lists.

## What exists now (to keep or replace)

- System fonts (SF Pro, SF Mono for code). Keep: it should look native.
- Colours in the CSS (`shell/ui/*.css`), light and dark: a moss green (`#356652`, `#4f8058`) for the selected tab and
  the brand, an ember orange (`#d97b1a` / `#f2a22a`) for actions like "Add Folders…", the system blue for links, a
  yellow for marked matches. The green and orange together don't yet read as one identity.
- The icon (`shell/src-tauri/icons/icon.png`) comes from DigUp, the open-source app this one started from. It needs
  its own.

## What is asked

1. **A name.** "Search Anything" is plain and hard to own. Ideas wanted: short, easy to say, works as a menu bar app's
   name, no clash with a well-known Mac app. A few directions with two or three names each, and why.
2. **An app icon** in the macOS style (the rounded square, depth and light of current Mac icons), from 16 px to
   1024 px, light and dark.
3. **A menu bar glyph**: a monochrome template image, 16–18 pt, readable at that size, with a state for "indexing"
   (for example a small progress mark) and one for "paused".
4. **A small palette** for the panel and Settings: one brand colour, one action colour (or the same), the match
   highlight, and how they sit on macOS's light and dark materials. It must pass contrast (WCAG AA) for text.
5. **A look at the search panel**: result rows, the preview, the empty state ("type what you remember"), the state
   while the first index is still being built.

## Constraints

- Native macOS first (Windows and Linux builds exist, so nothing that only makes sense with Mac chrome in the logo).
- No mascot or AI sparkle cliché: the app's promise is that it is local and calm, not that it is "AI".
- Text in the app is short and names what people see. Not how it works inside.
- Deliverables as SVG (glyph, icon master) and PNG at the icon sizes; colours as CSS custom properties for light and
  dark.
