# Started by BlenderSuite.ps1:  blender --factory-startup --python blender_setup.py -- <dir>
# Every area becomes a Text Editor on one text block. A timer syncs with files:
#   <dir>/seed.txt   written by the suite -> replaces the text, caret at end
#   <dir>/state.txt  written by Blender   -> current text content
import bpy, os, sys

d = sys.argv[sys.argv.index("--") + 1]
seed_path, state_path = os.path.join(d, "seed.txt"), os.path.join(d, "state.txt")
text = bpy.data.texts.new("langswap")
last_seed = [None]

def setup():
    for win in bpy.context.window_manager.windows:
        for area in win.screen.areas:
            area.type = 'TEXT_EDITOR'
            area.spaces.active.text = text
    return None

def tick():
    try:
        if os.path.exists(seed_path):
            mt = os.path.getmtime(seed_path)
            if mt != last_seed[0]:
                last_seed[0] = mt
                s = open(seed_path, encoding="utf-8").read()
                text.clear()
                text.write(s)
                lines = s.split("\n")
                text.cursor_set(len(lines) - 1, character=len(lines[-1]))
                for win in bpy.context.window_manager.windows:
                    for area in win.screen.areas:
                        area.tag_redraw()
        tmp = state_path + ".tmp"
        with open(tmp, "w", encoding="utf-8", newline="") as f:
            f.write(text.as_string())
        os.replace(tmp, state_path)
    except Exception as e:
        print("langswap tick error:", e)
    return 0.1

bpy.app.timers.register(setup, first_interval=0.5)
bpy.app.timers.register(tick, first_interval=1.0)
