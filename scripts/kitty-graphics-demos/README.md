# Kitty graphics demos

Run these Python 3 scripts in a Yinz pane or another Kitty graphics terminal.
They write raw escape sequences. Keep stdin and stdout on the terminal.

```sh
scripts/kitty-graphics-demos/run_all.sh       # demos 01–08, Enter to advance
python3 scripts/kitty-graphics-demos/01_basic_png.py
python3 scripts/kitty-graphics-demos/09_query.py
```

The display demos suppress replies with `q=2`. Run the query separately.
It switches stdin to raw mode and waits for a reply.

| Demo | Exercises |
|---|---|
| 01 | Display a PNG in one command |
| 02 | Send raw RGB and RGBA, then display them |
| 03 | Split an image across commands |
| 04 | Scale, offset and stack placements |
| 05 | Draw a virtual placement with Unicode placeholders |
| 06 | Add and select animation frames |
| 07 | Anchor one placement to another |
| 08 | Delete placements and free image data |
| 09 | Query PNG support |

Reuse [kittygfx.py](kittygfx.py) for framing, chunking and PNG encoding.
