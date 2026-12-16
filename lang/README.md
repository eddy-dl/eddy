# Translations

Eddy's interface strings live in the Slint sources as `@tr("English")`
(perhaps with a plural: `@tr("{n} file" | "{n} files" % n)`). English is the
source language: the msgid *is* the English text, so there is no English
catalog.

Each language is one gettext catalog at
`lang/<locale>/LC_MESSAGES/eddy-ui.po`, compiled into the app by Slint's
bundled translations (see `ui/build.rs`). A new catalog there is picked up
automatically at the next build; the language then shows up in
Settings → General.

## Adding a language

1. Copy the template (`lang/eddy-ui.pot`) to
   `lang/<locale>/LC_MESSAGES/eddy-ui.po`, where `<locale>` is a standard
   code (`de`, `es`, `pt_BR`, …), and set the header's `Language:` to the
   same code.
2. Translate every `msgstr`, keeping any `{}` placeholders exactly as they
   are (and plural entries' `msgstr[0]`/`msgstr[1]` both filled).
3. Set the header's `Plural-Forms` to your language's rule (the template
   carries English's `nplurals=2; plural=(n != 1);`).
4. Check it from the repo root:

   ```
   python3 tools/sync_po.py lang/<locale>/LC_MESSAGES/eddy-ui.po
   ```

   It should end with `0 missing, 0 unused`.
5. Send a pull request with the catalog.

## Keeping a catalog in step

New UI strings appear over time; run the check above on your catalog. It
lists `missing:` strings to add (with `--missing-json` for a machine
readable list) and `unused:` ones to drop (removable with `--prune`).

## The template

`lang/eddy-ui.pot` is generated — don't edit it by hand. Regenerate it
(after adding or changing UI strings) with:

```
python3 tools/sync_po.py --template
```

Each entry carries a `#:` reference to where the string is first used.
French (`fr`) is the one existing translation; it was written by an AI
model and corrections are welcome.
