"""Tests for rime_schema.py. Run: python3 -m unittest -v tools/double-pinyin-eval/test_rime_schema.py

The first group uses a small inline schema, so it needs no data. The second group reads a real flypy schema when
PINSHUO_RIME_SCHEMA_DIR points at a data copy (see README.md); it is skipped otherwise. Its expected codes were
checked against the running backend (docs/research/double-pinyin-eval.md), not copied from a table.
"""

import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rime_schema as rs  # noqa: E402

# Same shape as the flypy schema: derive, then xform to uppercase placeholders, then xlit to lowercase keys.
# The preedit rules match lowercase keys and the vowel-collapse rule comes last, as in the real schema.
MINI = """# Rime schema
speller:
  alphabet: abcdefghijklmnopqrstuvwxyz
  algebra:
    - erase/^xx$/
    - derive/^([aoe])([ioun])$/$1$1$2/
    - xform/^([aoe])(ng)?$/$1$1$2/
    - xform/(.)ai$/$1D/
    - xform/(.)an$/$1J/
    - xform/(.)ang$/$1H/
    - xform/(.)eng$/$1G/
    - xform/(.)ei$/$1W/
    - xlit/DJHGW/djhgw/  # placeholders to lowercase keys
translator:
  preedit_format:
    - xform/(^|[ '])aa/$1a/
    - xform/(\\w)d/$1ai/
    - xform/(\\w)j/$1an/
    - xform/(\\w)g/$1eng/
    - xform/(\\w)h/$1ang/
    - xform/(\\w)w/$1ei/
    - xform/([aoe])\\1(\\w)/$1$2/
"""


class MiniSchemaTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        path = Path(cls.tmp.name) / "mini.schema.yaml"
        path.write_text(MINI, encoding="utf-8")
        cls.schema = rs.Schema.load(path)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_loads_all_rules_and_skips_comments(self):
        self.assertEqual(len(self.schema.algebra), 9)
        self.assertEqual(len(self.schema.preedit), 7)

    def test_derive_keeps_the_original_and_xlit_lowercases_the_result(self):
        # "ai": derive adds "aai"; the xform gives "aD"; xlit gives "ad". The original "ai" stays.
        self.assertEqual(self.schema.spellings("ai"), ["ai", "ad"])
        self.assertEqual(self.schema.code("ai"), "ad")

    def test_xform_is_in_place(self):
        self.assertEqual(self.schema.spellings("a"), ["aa"])
        self.assertEqual(self.schema.spellings("ang"), ["ah"])

    def test_display_applies_preedit_rules_in_order(self):
        # "ad" -> "aai" by the d rule -> "ai" by the vowel collapse, which runs last.
        self.assertEqual(self.schema.display("ad"), "ai")
        self.assertEqual(self.schema.display("aa"), "a")
        self.assertEqual(self.schema.display("ah"), "ang")

    def test_erase_drops_a_spelling(self):
        self.assertEqual(self.schema.spellings("xx"), [])

    def test_inventory_reads_dictionary_codes(self):
        with tempfile.TemporaryDirectory() as tmp:
            dict_path = Path(tmp) / "d.dict.yaml"
            dict_path.write_text("# c\n---\nname: d\n...\n\u4e00\tyi\t1\n\u4f60\tni hao\t2\n\u5973\tn\u00fc\t3\n", encoding="utf-8")
            self.assertEqual(rs.inventory_from_dictionary([dict_path]), ["yi", "ni", "hao", "nv"])


@unittest.skipUnless(os.environ.get("PINSHUO_RIME_SCHEMA_DIR"), "set PINSHUO_RIME_SCHEMA_DIR to a data copy with double_pinyin_flypy.schema.yaml")
class FlypySchemaTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        path = Path(os.environ["PINSHUO_RIME_SCHEMA_DIR"]) / "double_pinyin_flypy.schema.yaml"
        cls.schema = rs.Schema.load(path)

    def test_zero_initial_codes(self):
        expected = {"a": "aa", "o": "oo", "e": "ee", "ai": "ad", "an": "aj", "ang": "ah", "ao": "ac",
                    "ei": "ew", "en": "ef", "eng": "eg", "er": "er", "ou": "oz"}
        for syl, code in expected.items():
            with self.subTest(syllable=syl):
                self.assertEqual(self.schema.code(syl), code)

    def test_ordinary_codes_and_displays(self):
        self.assertEqual(self.schema.code("hao"), "hc")
        self.assertEqual(self.schema.code("shuang"), "ul")
        self.assertEqual(self.schema.code("xian"), "xm")
        self.assertEqual(self.schema.display("hc"), "hao")
        self.assertEqual(self.schema.display("ul"), "shuang")
        self.assertEqual(self.schema.display("ad"), "ai")

    def test_some_syllables_have_two_spellings(self):
        # ai has a literal spelling "ai" and a derived one "ad": both type the same syllable.
        self.assertEqual(self.schema.spellings("ai"), ["ai", "ad"])


if __name__ == "__main__":
    unittest.main()
