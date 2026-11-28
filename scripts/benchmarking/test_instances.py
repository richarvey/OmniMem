"""A reset owns its temporary child, never the operator's scratch root."""

import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from instances import V7Instance


class ScratchTests(unittest.TestCase):
    def test_start_reset_stop_preserve_siblings(self):
        with tempfile.TemporaryDirectory() as root:
            sibling = Path(root) / "another-run.log"
            sibling.write_text("keep")
            manager = V7Instance(binary=sys.executable, data_dir=root)
            with (
                patch.object(manager, "_port_answers", return_value=False),
                patch.object(manager, "_wait_ready"),
                patch("instances.McpClient"),
                patch("instances.subprocess.Popen") as launch,
            ):
                manager.start()
                first = Path(launch.call_args.kwargs["env"]["OMNIMEM_DB"]).parent
                manager.reset()
                second = Path(launch.call_args.kwargs["env"]["OMNIMEM_DB"]).parent
                self.assertEqual(first.parent, Path(root))
                self.assertNotEqual(first, second)
                self.assertFalse(first.exists())
                self.assertTrue(second.is_dir())
                manager.stop()
            self.assertEqual(list(Path(root).iterdir()), [sibling])
            self.assertEqual(sibling.read_text(), "keep")
