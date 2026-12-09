import os
from pathlib import Path

from offloadmq_agent.meipass_keepalive import touch_tree


def test_touch_tree_refreshes_nested_files(tmp_path: Path) -> None:
    f = tmp_path / "certifi" / "cacert.pem"
    f.parent.mkdir()
    f.write_text("x")
    os.utime(f, (0, 0))
    os.utime(f.parent, (0, 0))
    touch_tree(str(tmp_path))
    assert f.stat().st_atime > 0 and f.stat().st_mtime > 0
    assert f.parent.stat().st_mtime > 0
