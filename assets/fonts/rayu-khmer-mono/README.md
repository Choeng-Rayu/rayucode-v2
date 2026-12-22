# Rayu Khmer Mono

A terminal font for Khmer: JetBrains Mono for Latin letters and code, Kantumruy
Pro for Khmer. Every Khmer letter is drawn exactly one or two columns wide, so
words have no gaps inside.

## Use it in Apple Terminal

1. Double-click both `.ttf` files and choose Install.
2. In Terminal, open Settings, Profiles, your profile, then Font, Change.
3. Choose Rayu Khmer Mono, Regular.
4. Start `rayu` in a new window.

Rayu checks the font of Terminal's default profile when it starts. For a window
with another profile, set `RAYU_KHMER_FONT=rayu` (or `system`) before starting.

Without this font Khmer is still readable, with small gaps inside words.

## Build it

Put the variable fonts from Google Fonts in `dl/k.ttf` (Kantumruy Pro) and
`dl/m.ttf` (JetBrains Mono), create an empty `out` folder, install `fonttools`,
and run `python build/make_font.py` from the folder that holds `dl` and `out`.

## License

SIL Open Font License 1.1, like both source fonts. See `OFL.txt`.
