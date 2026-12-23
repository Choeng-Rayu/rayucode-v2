# Rayu Khmer

The Khmer letters of Rayu's terminal UI. The font has three styles, with the letters
of Kantumruy Pro, Noto Sans Khmer and Siemreap. Rayu uses the last one, which is like
Khmer OS: in a terminal the three look almost the same.

Terminals draw text in columns. Khmer letters join, stack and are up to twice as
wide as a column, and every terminal handles that in its own way: letters overlap,
move or disappear. So Rayu joins the letters itself. This font has each letter group
ready-made and cut into pieces of exactly one column, and Rayu prints the pieces like
icons. The font has only these private characters, so it changes no other text.

## Use it

The installer of Rayu asks for the letters you want, installs the font and sets your terminal
up for it. The font is part of Rayu, so nothing is downloaded. Whoever got Rayu in
another way gets the font when the first Khmer letter is drawn.

Run `/config-font` in Rayu to change it. It shows the same line with these letters and
with those of the terminal, and saves the ones you choose.

Rayu never prints its letters where they would be boxes: in a terminal that was opened
before the font was there, or that can use only one font. It says what to do instead.

| Terminal | What it needs |
| --- | --- |
| Apple Terminal | Nothing else |
| VS Code, and editors made from it | `'Rayu Khmer'` at the end of `terminal.integrated.fontFamily`. `/config-font` adds it |
| GNOME Terminal, Konsole, Xfce Terminal, kitty, Alacritty on Linux | Close it and open it again after the font is installed |
| Windows Terminal 1.21 or newer (not tested yet) | `'Rayu Khmer'` at the end of `font.face`. `/config-font` adds it. Then close it and open it again |
| xterm | Cannot show it. Choose the letters of the terminal |

Over SSH the font has to be on the computer with the terminal, so run `/config-font`
once in Rayu there, and then on the other computer.

If Rayu does not recognize that your terminal is set up, `RAYU_KHMER_FONT` forces
its letters with `siemreap`. `terminal` turns them off.

Copy Khmer text inside Rayu. A selection made by the terminal itself holds the private
characters instead.

## Remove it

Choose the letters of the terminal in `/config-font`. Then delete
`RayuKhmer-Regular.ttf` and `RayuKhmer-Bold.ttf` from your fonts:
`~/Library/Fonts` on macOS, `~/.local/share/fonts` on Linux,
`%LOCALAPPDATA%\Microsoft\Windows\Fonts` on Windows.

## Change it

`pieces.txt` lists the letter groups. Both the font builder and the terminal UI
(`crates/rayucode-tui/src/tui/khmer_pieces.rs`) number the pieces from it, in the same
order. A number that was released must keep its piece, or Rayu and an installed font
would disagree. So add new groups only after the last ones, and raise `VERSION` in
`build/make_font.py`: Rayu replaces installed fonts that are older.

To add a style, add its font to `STYLES` and a free range to `FIRST` in
`build/make_font.py`, the same range to `FIRST` in `khmer_pieces.rs`, and a name to
`Letters` in `khmer_font.rs`. Fonts without a bold get one from the builder.

To build the font, put these files from Google Fonts into one folder, with their
original names, and run the commands below:
`KantumruyPro[wght].ttf`, `NotoSansKhmer[wdth,wght].ttf`, `Siemreap.ttf`.

```sh
pip install fonttools uharfbuzz skia-pathops
python build/make_font.py path/to/that/folder .
```

## License

SIL Open Font License 1.1, like the three fonts. See `OFL.txt`. Siemreap is the release
of Khmer OS Siemreap under this license, by its designer Danh Hong. Both names are
reserved for the original font, so this one and its style have other names.
