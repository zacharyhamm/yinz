"""Run the examples against an in-memory receiver and a private terminal."""

import io
import os
from pathlib import Path
import re
import runpy
import sys
import termios
import unittest
from unittest.mock import patch

DEMOS = Path(__file__).resolve().parents[1]
with patch.object(sys, "path", [str(DEMOS), *sys.path]):
    import kittygfx


class GraphicsDemos(unittest.TestCase):
    @patch("time.sleep", return_value=None)
    def test_display_commands_suppress_terminal_replies(self, _delay):
        displays = sorted(DEMOS.glob("[0-9]*.py"))
        displays.remove(DEMOS / "09_query.py")
        self.assertTrue(displays)
        for script in displays:
            with self.subTest(demo=script.name), io.BytesIO() as output:
                with patch("sys.stdout", io.TextIOWrapper(output, encoding="utf8")) as stream:
                    runpy.run_path(str(script))
                    stream.flush()
                    commands = re.findall(rb"\x1b_G([^;\x1b]+)", output.getvalue())
                self.assertTrue(commands)
                continuing = False
                for control in commands:
                    fields = control.split(b",")
                    if not continuing:
                        self.assertIn(b"q=2", fields)
                    continuing = b"m=1" in fields
                self.assertFalse(continuing, "unterminated transfer")
                if script.name == "03_chunked_transfer.py":
                    self.assertIn(b"m=1", commands[0].split(b","))
                    self.assertIn(b"m=0", commands[-1].split(b","))

    def test_query_enters_raw_mode_before_sending_and_restores_the_terminal(self):
        master, slave = os.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        original = termios.tcgetattr(slave)

        def answer(command):
            self.assertIn(b"a=q", command)
            flags = termios.tcgetattr(slave)[3]
            self.assertFalse(flags & (termios.ECHO | termios.ICANON))

        with (
            patch("sys.stdin") as stdin,
            patch("sys.stdout", io.StringIO()) as output,
            patch.object(kittygfx, "emit", side_effect=answer) as send,
        ):
            stdin.fileno.return_value = slave
            stdin.buffer.read.side_effect = [bytes([b]) for b in b"\x1b_Gi=1;OK\x1b\\"]
            runpy.run_path(str(DEMOS / "09_query.py"))
            send.assert_called_once()
            self.assertIn("i=1;OK", output.getvalue())
        self.assertEqual(termios.tcgetattr(slave), original)
