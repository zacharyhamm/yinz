"""Exercise the forwarded terminal fixture without a display or a live SSH server."""
import unittest
from unittest.mock import patch

from src.unit.native_terminal import forward


class ForwardTest(unittest.TestCase):
    def setUp(self):
        self.output = bytearray()
        self.geometry = (32, 128, 1024, 512)
        self.enterContext(patch.multiple(
            forward, pending=b"", sequence=0, reported=None,
            size=lambda: self.geometry, out=self.write,
        ))

    def write(self, data):
        self.output.extend(data.encode() if isinstance(data, str) else data)

    def test_repeated_resize_preserves_new_input_markers(self):
        forward.report_size()
        forward.pending = b"x"
        forward.consume()
        self.assertTrue(self.output.endswith(b"0002:KEY-78"))
        before = bytes(self.output)
        forward.report_size()
        self.assertEqual(self.output, before)

    def test_pixel_resize_clears_only_below_the_scene(self):
        forward.report_size()
        self.output.clear()
        forward.run(7, "scene")
        self.assertIn(f"\033[{forward.TOP - 1};1H0002:SCENE-7".encode(), self.output)
        self.output.clear()
        self.geometry = (32, 128, 1152, 576)
        forward.report_size()
        self.assertIn(f"\033[{forward.TOP};1H\033[J".encode(), self.output)
        self.assertTrue(self.output.endswith(b"0003:SIZE-32x128-1152x576"))

    def test_input_reports_can_split_at_any_byte(self):
        for report, marker in [
            (b"\033[<0;123;23M", b"MOUSE-0-23-123"),
            (b"\033[<0;123;23m", b"MOUSE-UP-0-23-123"),
            (b"\033[I", b"FOCUS-IN"),
            (b"\033[200~paste\033[201~", b"PASTE-paste"),
        ]:
            for offset in range(1, len(report)):
                with self.subTest(report=report, offset=offset):
                    self.output.clear()
                    forward.pending = report[:offset]
                    forward.consume()
                    self.assertFalse(self.output)
                    forward.pending += report[offset:]
                    forward.consume()
                    self.assertTrue(self.output.endswith(marker))
                    self.assertFalse(forward.pending)
