"""Every generated host stub and the hand-written D3D11/D3D10 stubs in host/src/native.rs check
winemetal's thread-local MTLD3DNotImplemented flag after their call (DXMTRS step 5b Task 16).
    python3 -m unittest vm/d3d/tests/test_notimpl.py"""
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "vm", "d3d"))
import gen  # noqa: E402

BUILD = os.environ.get("BUILD_DIR") or os.path.join(ROOT, "build")
INCLUDE = os.environ.get("I") or os.path.join(BUILD, "dxmt-native", "install", "include-native")
RULES = os.path.join(ROOT, "vm", "d3d", "rules.txt")
NATIVE_RS = os.path.join(ROOT, "vm", "d3d", "host", "src", "native.rs")
DISPATCH_TABLES_RS = os.path.join(ROOT, "vm", "d3d", "host", "src", "dispatch", "tables.rs")


def missing_notimpl_stubs(stubs_text, calls):
    """Return the list of (mid, name) for generated stubs that do not check mn_not_impl_hit()."""
    missing = []
    for mid in sorted(calls):
        c = calls[mid]
        if c.mode in ("special", "refuse"):
            continue
        marker = f"pub unsafe extern \"C\" fn mn_d3d_stub_{mid}(params: *mut c_void) -> u32"
        start = stubs_text.find(marker)
        if start < 0:
            missing.append((mid, c.name))
            continue
        end = stubs_text.index("\n}", start)
        body = stubs_text[start:end]
        ret = "&raw mut a.ret" if c.ret == "HRESULT" else "core::ptr::null_mut()"
        want = f"if mn_not_impl_hit() {{ return mn_d3d_not_in_dxmt({mid}, {ret}); }}"
        if want not in body:
            missing.append((mid, c.name))
    return missing


class NotImplTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.m = gen.load(INCLUDE, RULES)
        cls.rules = gen.parse_rules(gen.read(RULES), cls.m)
        cls.calls = gen.classify(cls.m, cls.rules)
        cls.stubs = gen.emit_stubs(cls.m, cls.rules, cls.calls)

    def test_every_generated_stub_checks_flag(self):
        missing = missing_notimpl_stubs(self.stubs, self.calls)
        self.assertEqual(missing, [], f"{len(missing)} stubs missing mn_not_impl check, first: {missing[:5]}")

    def test_stub_without_flag_fails_check(self):
        first_mid = next(mid for mid in sorted(self.calls) if self.calls[mid].mode not in ("special", "refuse"))
        ret = "&raw mut a.ret" if self.calls[first_mid].ret == "HRESULT" else "core::ptr::null_mut()"
        target = f"if mn_not_impl_hit() {{ return mn_d3d_not_in_dxmt({first_mid}, {ret}); }}"
        self.assertIn(target, self.stubs)
        broken = self.stubs.replace(target, "", 1)
        self.assertEqual(missing_notimpl_stubs(broken, self.calls), [(first_mid, self.calls[first_mid].name)])

    def test_native_rs_and_dispatch_plumbing(self):
        native = gen.read(NATIVE_RS)
        for fn in (
            "mn_d3d_flush1_stub",
            "create_stub!",
            "mn_d3d_update11_stub",
            "mn_d3d_update1_11_stub",
            "mn_d3d_update10_stub",
            "mn_d3d_map11_stub",
            "mn_d3d_map10_buffer_stub",
            "map10_tex_stub!",
            "mn_d3d_get_pieces_stub",
        ):
            self.assertIn(fn, native)
        self.assertGreaterEqual(native.count("not_impl_hit()"), 9)
        dispatch = gen.read(DISPATCH_TABLES_RS)
        self.assertIn('"MTLD3DNotImplemented"', dispatch)
        self.assertIn("mn_not_impl", dispatch)


if __name__ == "__main__":
    unittest.main()
