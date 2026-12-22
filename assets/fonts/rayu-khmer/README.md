# Rayu Khmer

The Khmer letters of Rayu's terminal UI. They are those of Kantumruy Pro.

Terminals draw text in columns. Khmer letters join, stack and are up to twice as
wide as a column, and every terminal handles that in its own way: letters overlap,
move or disappear. So Rayu joins the letters itself. This font has each letter group
ready-made and cut into pieces of exactly one column, and Rayu prints the pieces like
icons. The font has only these private characters, so it changes no other text.

## Use it

Run `/config-font` in Rayu. It installs the font, shows the same line with Rayu's
letters and with those of the terminal, and saves the one you choose.

| Terminal | What it needs |
| --- | --- |
| Apple Terminal | Nothing else |
| VS Code, and editors made from it | `'Rayu Khmer'` at the end of `terminal.integrated.fontFamily`. `/config-font` adds it |
| GNOME Terminal, Konsole, Xfce Terminal, kitty, Alacritty on Linux | Close it and open it again after the font is installed |
| Windows Terminal 1.21 or newer (not tested yet) | `'Rayu Khmer'` at the end of `font.face`. `/config-font` adds it. Then close it and open it again |
| xterm | Cannot show it. Choose the letters of the terminal |

Over SSH the font has to be on the computer with the terminal, so run `/config-font`
once in Rayu there, and then on the other computer.

If Rayu does not recognize that your terminal is set up, `RAYU_KHMER_FONT=rayu`
forces its letters. `RAYU_KHMER_FONT=terminal` turns them off.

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

To build the font, download the variable font of Kantumruy Pro from Google Fonts and
run:

```sh
pip install fonttools uharfbuzz skia-pathops
python build/make_font.py 'KantumruyPro[wght].ttf' .
```

## License

SIL Open Font License 1.1, like Kantumruy Pro. See `OFL.txt`.
