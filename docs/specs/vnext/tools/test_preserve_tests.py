"""Self-test for preserve_tests.py: the G2 behavior diff can fail (REQ-TST-015 spirit).

Each case builds a small BASE and HEAD tree on disk and runs the real comparison through the
CLI entry point. Rejections: one case per forbidden change in the T2.0 brief. Acceptances: one
case per change Phase 2 makes on purpose.

Verifies: REQ-ARCH-007/AC1
"""
import io
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import preserve_tests as pt  # noqa: E402

CARGO = '[package]\nname = "demo"\nversion = "0.0.0"\nedition = "2024"\n'
LIB = "pub mod ui;\npub mod control_api;\n"
UI = '''pub fn render(x: u32) -> u32 { x + 1 }

#[cfg(test)]
mod tests {
    use super::*;

    /// Renders one frame.
    #[test]
    fn renders_one_frame() {
        let out = crate::ui::render(1);
        assert_eq!(out, 2, "one frame");
    }

    #[test]
    #[should_panic(expected = "boom")]
    fn panics_on_boom() {
        panic!("boom");
    }
}
'''
API = '''pub struct Oracle;
impl Oracle { pub fn new() -> Self { Oracle } pub fn ok(&self) -> bool { true } }
'''
IT = '''use demo::control_api::Oracle;

#[tokio::test]
async fn oracle_is_ok() {
    let o = demo::control_api::Oracle::new();
    assert!(o.ok());
}

proptest::proptest! {
    #![proptest_config(ProptestConfig { cases: 24, .. ProptestConfig::default() })]
    #[test]
    fn any_value_renders(x in 0u32..100) {
        prop_assert_eq!(demo::ui::render(x), x + 1);
    }
}
'''
SNAP = "---\nsource: src/ui.rs\nexpression: out\n---\n2\n"

BASE = {
    "Cargo.toml": CARGO,
    "src/lib.rs": LIB,
    "src/ui.rs": UI,
    "src/control_api.rs": API,
    "tests/oracle.rs": IT,
    "src/snapshots/demo__ui__tests__frame.snap": SNAP,
}


def write_tree(root: str, files: dict) -> None:
    for rel, text in files.items():
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(text)


class DiffCase(unittest.TestCase):
    def diff(self, head: dict, base: dict | None = None) -> tuple[int, str]:
        with tempfile.TemporaryDirectory() as b, tempfile.TemporaryDirectory() as h:
            write_tree(b, BASE if base is None else base)
            write_tree(h, head)
            out = io.StringIO()
            code = pt.run(b, h, b, out=out)
            return code, out.getvalue()

    def head_with(self, changes: dict) -> dict:
        files = dict(BASE)
        for path, value in changes.items():
            if value is None:
                files.pop(path, None)
            else:
                files[path] = value
        return files

    def rejects(self, head: dict, needle: str, base: dict | None = None) -> None:
        code, out = self.diff(head, base)
        self.assertEqual(code, 1, out)
        self.assertIn(needle, out)

    def accepts(self, head: dict, base: dict | None = None) -> str:
        code, out = self.diff(head, base)
        self.assertEqual(code, 0, out)
        return out


class Rejects(DiffCase):
    """Verifies: REQ-ARCH-007/AC1 — every forbidden change fails the diff."""

    def test_identical_trees_pass(self):
        """Verifies: REQ-ARCH-007/AC1 (control: the fixture itself passes)"""
        self.accepts(dict(BASE))

    def test_missing_test(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace('''    #[test]
    #[should_panic(expected = "boom")]
    fn panics_on_boom() {
        panic!("boom");
    }
''', "")
        self.rejects(self.head_with({"src/ui.rs": ui}), "missing test at head: panics_on_boom")

    def test_assertion_changed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace('assert_eq!(out, 2, "one frame")', 'assert_ne!(out, 2, "one frame")')
        self.rejects(self.head_with({"src/ui.rs": ui}), "body changed: renders_one_frame")

    def test_assertion_removed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace('        assert_eq!(out, 2, "one frame");\n', "")
        self.rejects(self.head_with({"src/ui.rs": ui}), "body changed: renders_one_frame")

    def test_expected_value_changed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace("assert_eq!(out, 2,", "assert_eq!(out, 3,")
        self.rejects(self.head_with({"src/ui.rs": ui}), "body changed: renders_one_frame")

    def test_literal_changed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace('"one frame"', '"a frame"')
        self.rejects(self.head_with({"src/ui.rs": ui}), "body changed: renders_one_frame")

    def test_call_changed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace("crate::ui::render(1)", "crate::ui::render_fast(1)")
        self.rejects(self.head_with({"src/ui.rs": ui}), "body changed: renders_one_frame")

    def test_type_qualified_call_changed(self):
        """Verifies: REQ-ARCH-007/AC1 (CamelCase segments are kept, not collapsed)"""
        it = IT.replace("Oracle::new()", "Other::new()")
        self.rejects(self.head_with({"tests/oracle.rs": it}), "body changed: oracle_is_ok")

    def test_ignore_added(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace("    #[test]\n    fn renders_one_frame", "    #[test]\n    #[ignore]\n    fn renders_one_frame")
        self.rejects(self.head_with({"src/ui.rs": ui}), "attributes changed: renders_one_frame")

    def test_should_panic_changed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace('#[should_panic(expected = "boom")]', "#[should_panic]")
        self.rejects(self.head_with({"src/ui.rs": ui}), "attributes changed: panics_on_boom")

    def test_test_attribute_replaced(self):
        """Verifies: REQ-ARCH-007/AC1 (`#[test]` -> a plain fn: the test no longer exists)"""
        ui = UI.replace("    #[test]\n    fn renders_one_frame", "    #[allow(dead_code)]\n    fn renders_one_frame")
        self.rejects(self.head_with({"src/ui.rs": ui}), "missing test at head: renders_one_frame")

    def test_tokio_flavor_changed(self):
        """Verifies: REQ-ARCH-007/AC1 (`#[tokio::test]` -> another test attribute)"""
        it = IT.replace("#[tokio::test]", '#[tokio::test(flavor = "multi_thread")]')
        self.rejects(self.head_with({"tests/oracle.rs": it}), "attributes changed: oracle_is_ok")

    def test_cfg_on_test_stops_compiling(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace("    #[test]\n    fn renders_one_frame", '    #[test]\n    #[cfg(feature = "never")]\n    fn renders_one_frame')
        self.rejects(self.head_with({"src/ui.rs": ui}), "cfg changed: renders_one_frame")

    def test_cfg_on_enclosing_module(self):
        """Verifies: REQ-ARCH-007/AC1 (moved into a module gated off)"""
        ui = UI.replace("#[cfg(test)]\nmod tests {", "#[cfg(test)]\n#[cfg(any())]\nmod tests {")
        self.rejects(self.head_with({"src/ui.rs": ui}), "cfg changed: renders_one_frame")

    def test_cfg_on_module_declaration(self):
        """Verifies: REQ-ARCH-007/AC1 (`#[cfg(..)] mod x;` in the parent file gates the moved tests)"""
        head = self.head_with({"src/lib.rs": '#[cfg(feature = "tui")]\npub mod ui;\npub mod control_api;\n'})
        self.rejects(head, "cfg changed: renders_one_frame")

    def test_moved_into_a_file_no_crate_compiles(self):
        """Verifies: REQ-ARCH-007/AC1 (a file no `mod` declaration reaches is not compiled)"""
        tests_body = UI.split("#[cfg(test)]\nmod tests {\n", 1)[1].rsplit("}\n", 1)[0]
        head = self.head_with({"src/ui.rs": UI.split("#[cfg(test)]")[0], "src/ui/tests.rs": tests_body})
        self.rejects(head, "not compiled at head: renders_one_frame")

    def test_proptest_cases_lowered(self):
        """Verifies: REQ-ARCH-007/AC1"""
        it = IT.replace("cases: 24", "cases: 1")
        self.rejects(self.head_with({"tests/oracle.rs": it}), "attributes changed: any_value_renders")

    def test_proptest_strategy_narrowed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        it = IT.replace("0u32..100", "0u32..1")
        self.rejects(self.head_with({"tests/oracle.rs": it}), "body changed: any_value_renders")

    def test_snapshot_bytes_changed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        head = self.head_with({"src/snapshots/demo__ui__tests__frame.snap": SNAP.replace("2\n", "3\n")})
        self.rejects(head, "snapshot bytes changed: src/snapshots/demo__ui__tests__frame.snap")

    def test_snapshot_renamed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        head = dict(BASE)
        head.pop("src/snapshots/demo__ui__tests__frame.snap")
        head["src/snapshots/demo__tui__tests__frame.snap"] = SNAP
        self.rejects(head, "snapshot missing or renamed at head: src/snapshots/demo__ui__tests__frame.snap")

    def test_snapshot_deleted(self):
        """Verifies: REQ-ARCH-007/AC1"""
        head = dict(BASE)
        head.pop("src/snapshots/demo__ui__tests__frame.snap")
        self.rejects(head, "snapshot missing or renamed at head")

    def test_snapshot_elsewhere_in_scope(self):
        """Verifies: REQ-ARCH-007/AC1 (any `**/snapshots/*.snap`, not only src/snapshots)"""
        base = dict(BASE, **{"tests/snapshots/oracle__x.snap": SNAP})
        head = dict(BASE, **{"tests/snapshots/oracle__x.snap": SNAP + "\n"})
        self.rejects(head, "snapshot bytes changed: tests/snapshots/oracle__x.snap", base=base)

    def test_duplicate_name_at_head(self):
        """Verifies: REQ-ARCH-007/AC1"""
        it = IT + "\n#[test]\nfn renders_one_frame() {}\n"
        self.rejects(self.head_with({"tests/oracle.rs": it}), "duplicate test name at head: renders_one_frame")

    def test_duplicate_name_at_base(self):
        """Verifies: REQ-ARCH-007/AC1"""
        it = IT + "\n#[test]\nfn renders_one_frame() {}\n"
        base = dict(BASE, **{"tests/oracle.rs": it})
        self.rejects(dict(base), "duplicate test name at base: renders_one_frame", base=base)


class Accepts(DiffCase):
    """Verifies: REQ-ARCH-007/AC1 — every change Phase 2 makes on purpose passes."""

    def test_test_moved_to_another_file_and_module(self):
        """Verifies: REQ-ARCH-007/AC1 (inline `mod tests` -> `src/tui/mod.rs` + `tests.rs`)"""
        tests_body = UI.split("#[cfg(test)]\nmod tests {\n", 1)[1].rsplit("}\n", 1)[0]
        head = self.head_with({"src/lib.rs": "pub mod tui;\npub mod ui { pub use crate::tui::*; }\npub mod control_api;\n", "src/ui.rs": None, "src/tui/mod.rs": UI.split("#[cfg(test)]")[0] + "#[cfg(test)]\nmod tests;\n", "src/tui/tests.rs": tests_body.replace("crate::ui::render", "crate::tui::render")})
        out = self.accepts(head)
        self.assertIn("2 test(s) moved to another file", out)

    def test_use_lines_changed_inside_and_outside_bodies(self):
        """Verifies: REQ-ARCH-007/AC1"""
        ui = UI.replace("    use super::*;\n", "    use crate::tui::render;\n    use std::fmt::Write as _;\n")
        ui = ui.replace("        let out = crate::ui::render(1);",
                        "        use crate::tui::{render, render as r};\n        let out = crate::ui::render(1);")
        it = IT.replace("use demo::control_api::Oracle;", "use demo::proxy::{Oracle, Other};")
        self.accepts(self.head_with({"src/ui.rs": ui, "tests/oracle.rs": it}))

    def test_module_paths_in_bodies_changed(self):
        """Verifies: REQ-ARCH-007/AC1 (`crate::ui::render` -> `crate::tui::render`, `control_api::X` -> `proxy::X`)"""
        ui = UI.replace("crate::ui::render(1)", "crate::tui::screens::render(1)")
        it = IT.replace("demo::control_api::Oracle::new()", "demo::proxy::Oracle::new()")
        it = it.replace("demo::ui::render(x)", "render(x)")
        self.accepts(self.head_with({"src/ui.rs": ui, "tests/oracle.rs": it}))

    def test_formatting_only(self):
        """Verifies: REQ-ARCH-007/AC1 (whitespace, line breaks, comments, trailing comma)"""
        ui = UI.replace('assert_eq!(out, 2, "one frame");',
                        'assert_eq!(\n            out, // the frame\n            2,\n            "one frame", /* why */\n        );')
        ui = ui.replace("/// Renders one frame.", "/// Renders exactly one frame (reworded).")
        self.accepts(self.head_with({"src/ui.rs": ui}))

    def test_new_tests_are_listed_not_failed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        it = IT + "\n#[test]\nfn brand_new_check() { assert!(true); }\n"
        out = self.accepts(self.head_with({"tests/oracle.rs": it}))
        self.assertIn("new test at head: brand_new_check", out)

    def test_lint_allow_added_to_a_long_test(self):
        """Verifies: REQ-ARCH-007/AC1 (design §5: long tests carry `#[allow(clippy::too_many_lines)]`)"""
        ui = UI.replace("    #[test]\n    fn renders_one_frame",
                        '    #[test]\n    #[allow(clippy::too_many_lines, reason = "fixture")]\n    fn renders_one_frame')
        self.accepts(self.head_with({"src/ui.rs": ui}))

    def test_new_snapshot_is_listed(self):
        """Verifies: REQ-ARCH-007/AC1"""
        out = self.accepts(self.head_with({"src/snapshots/demo__ui__tests__extra.snap": SNAP}))
        self.assertIn("new snapshot at head: src/snapshots/demo__ui__tests__extra.snap", out)


class GitTrees(unittest.TestCase):
    """Verifies: REQ-ARCH-007/AC1 — the CLI reads git revisions, as `gate.sh G2` runs it."""

    def git(self, cwd: str, *args: str) -> None:
        subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", *args], cwd=cwd,
                       check=True, capture_output=True)

    def test_compares_two_revisions(self):
        """Verifies: REQ-ARCH-007/AC1"""
        with tempfile.TemporaryDirectory() as repo:
            self.git(repo, "init", "-q")
            write_tree(repo, BASE)
            self.git(repo, "add", "-A")
            self.git(repo, "commit", "-q", "-m", "base")
            self.git(repo, "tag", "base")
            write_tree(repo, {"src/ui.rs": UI.replace("assert_eq!(out, 2,", "assert_eq!(out, 9,")})
            self.git(repo, "commit", "-q", "-am", "weaken")
            out = io.StringIO()
            self.assertEqual(pt.run("base", "base", repo, out=out), 0, out.getvalue())
            out = io.StringIO()
            self.assertEqual(pt.run("base", "HEAD", repo, out=out), 1, out.getvalue())
            self.assertIn("body changed: renders_one_frame", out.getvalue())

    def test_unknown_revision_is_a_usage_error(self):
        """Verifies: REQ-ARCH-007/AC1"""
        with tempfile.TemporaryDirectory() as repo:
            self.git(repo, "init", "-q")
            err = io.StringIO()
            old, sys.stderr = sys.stderr, err
            try:
                self.assertEqual(pt.run("no-such-rev", "HEAD", repo, out=io.StringIO()), 2)
            finally:
                sys.stderr = old


if __name__ == "__main__":
    unittest.main()
