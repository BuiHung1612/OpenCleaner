"""Test the installer with a fake release, mount, signer, app and Trash."""

from pathlib import Path
import os
import subprocess
import sys
import tempfile
import unittest


INSTALL = Path(__file__).resolve().parents[2] / "install.sh"
MOCK = r'''
from pathlib import Path
import os, shutil, sys

name = Path(sys.argv[0]).name
args = sys.argv[1:]
if name == "uname":
    print("Darwin")
elif name == "curl":
    file = Path(args[args.index("-o") + 1])
    if file.name == "oce":
        file.write_text("#!/bin/sh\ntest \"$1 $2\" = 'mcp install'\n")
    else:
        file.touch()
elif name == "hdiutil":
    if args[0] == "attach":
        mount = Path(args[args.index("-mountpoint") + 1])
        app = mount / "OpenCleaner.app"
        app.mkdir(parents=True)
        (app / "version").write_text("new")
    else:
        shutil.rmtree(args[-1])
elif name == "codesign":
    obj = Path(args[-1])
    requirement = args[args.index("-R") + 1]
    identity = "io.github.opencleaner" if obj.suffix == ".app" else "oce-macos"
    expected = '=identifier "' + identity + '" and certificate leaf = H"b3c3220a77757310f2d1dbae37de039457dbc612"'
    assert requirement == expected, requirement
    invalid = os.environ.get("FAIL") == "signer" or (
        os.environ.get("FAIL") == "stage_signer" and obj.parent.name.startswith(".opencleaner-install.")
    )
    if invalid:
        sys.exit(1)
elif name == "ditto":
    if os.environ.get("FAIL") == "copy":
        Path(args[-1]).mkdir()  # a partial staged copy
        sys.exit(1)
    shutil.copytree(args[0], args[1])
elif name == "defaults":
    print("0.3.30")
elif name == "osascript":
    script = args[args.index("-e") + 1]
    if "renamex_np" in script:
        if os.environ.get("FAIL") == "swap":
            sys.exit(1)
        if sys.platform == "darwin":
            # Exercise the real atomic rename only on files inside this test's scratch folder.
            os.execv("/usr/bin/osascript", ["/usr/bin/osascript", *args])
        src, dst = map(Path, args[-3:-1])
        if args[-1] == "2":
            held = src.parent / "fake-swap"
            dst.rename(held)
            src.rename(dst)
            held.rename(src)
        else:
            assert not dst.exists()
            src.rename(dst)
    elif "trashItemAtURL" in script:
        if os.environ.get("FAIL") == "trash":
            sys.exit(1)
        obj = Path(args[-1])
        if obj.is_dir():
            shutil.rmtree(obj)
        else:
            obj.unlink()
    else:
        assert " to quit" in script      # do not contact the real app
else:
    raise AssertionError("unexpected executable: " + name)
'''


class InstallerTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        tools = root / "tools"
        tools.mkdir()
        shim = tools / "mock"
        shim.write_text(f"#!{sys.executable}\n" + MOCK)
        shim.chmod(0o700)
        for command in ("uname", "curl", "hdiutil", "codesign", "ditto", "defaults", "osascript", "open"):
            (tools / command).symlink_to(shim)
        self.dest = root / "Applications with spaces"
        self.app = self.dest / "OpenCleaner.app"
        self.bin = root / "bin with spaces"
        self.env = {
            **os.environ,
            "PATH": f"{tools}:{os.environ['PATH']}",
            "OPENCLEANER_DIR": str(self.dest),
            "OPENCLEANER_BIN": str(self.bin),
            "TMPDIR": tmp.name,
        }

    def install(self, *args, fail=""):
        return subprocess.run(
            ["sh", INSTALL, *args],
            env={**self.env, "FAIL": fail}, capture_output=True, text=True, timeout=25,
        )

    def prepare_old(self):
        self.app.mkdir(parents=True)
        (self.app / "version").write_text("old")

    def test_backup_is_preserved_when_trash_refuses(self):
        self.prepare_old()
        result = self.install(fail="trash")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.app / "version").read_text(), "new")
        stages = list(self.dest.glob(".opencleaner-install.*"))
        self.assertEqual(len(stages), 1)
        self.assertEqual((stages[0] / "OpenCleaner.app" / "version").read_text(), "old")
        self.assertIn("Kept the previous version", result.stderr)

    def test_failed_copy_verification_or_swap_leaves_old_app(self):
        self.prepare_old()
        for fail in ("signer", "copy", "stage_signer", "swap"):
            with self.subTest(fail=fail):
                result = self.install(fail=fail)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual((self.app / "version").read_text(), "old")

    def test_fresh_install_and_mcp_use_pinned_signature(self):
        result = self.install("--mcp")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.app / "version").read_text(), "new")
        self.assertTrue((self.bin / "oce").is_file())
        self.assertFalse(list(self.dest.glob(".opencleaner-install.*")))

    def test_mcp_rejected_signature_leaves_existing_binary_and_does_not_install_app(self):
        self.bin.mkdir()
        (self.bin / "oce").write_text("old binary")
        result = self.install("--mcp-only", fail="signer")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual((self.bin / "oce").read_text(), "old binary")
        self.assertFalse(self.app.exists())


if __name__ == "__main__":
    unittest.main()
