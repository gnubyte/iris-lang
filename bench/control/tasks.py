"""Task definitions for the Python-versus-Iris control experiment.

Every task has one wording, one signature per language, examples the model sees, and
hidden checks it does not see. `make_sheets.py` turns this into the two task sheets;
`score.py` runs the answers. Errors are `Err(...)` in Iris and `ValueError` in Python.
"""

IRIS_HEADER = '''class Item:
    name: str
    price: float
    qty: int

enum Expr:
    Num(value: float)
    Add(left: Expr, right: Expr)
    Mul(left: Expr, right: Expr)
    Neg(inner: Expr)

class Sale:
    region: str
    amount: float
    units: int

class Stats:
    total: float
    units: int
    average: float

enum Op:
    Add(sku: str, qty: int)
    Remove(sku: str, qty: int)
    Rename(old: str, new: str)
'''

PY_HEADER = '''from __future__ import annotations
from dataclasses import dataclass

@dataclass
class Item:
    name: str
    price: float
    qty: int

@dataclass
class Num:
    value: float

@dataclass
class Add:
    left: "Expr"
    right: "Expr"

@dataclass
class Mul:
    left: "Expr"
    right: "Expr"

@dataclass
class Neg:
    inner: "Expr"

Expr = Num | Add | Mul | Neg

@dataclass
class Sale:
    region: str
    amount: float
    units: int

@dataclass
class Stats:
    total: float
    units: int
    average: float

@dataclass
class AddStock:
    sku: str
    qty: int

@dataclass
class RemoveStock:
    sku: str
    qty: int

@dataclass
class Rename:
    old: str
    new: str

Op = AddStock | RemoveStock | Rename
'''


def T(name, text, iris_sig, py_sig, iris_examples, py_examples, iris_hidden=(), py_hidden=(), tier="basic"):
    return dict(name=name, text=text, iris_sig=iris_sig, py_sig=py_sig, iris_examples=list(iris_examples),
                py_examples=list(py_examples), iris_hidden=list(iris_hidden), py_hidden=list(py_hidden), tier=tier)


TASKS = [
    # ---------------------------------------------------------------- basic tier (the original suite)
    T("word_freq",
      "Count how often each word occurs. Words are maximal runs of letters, compared case-insensitively (keys are lowercase); everything else separates words.",
      "def word_freq(text: str) -> dict[str, int]",
      "def word_freq(text: str) -> dict[str, int]",
      ['word_freq("the cat and the hat") == {"the": 2, "cat": 1, "and": 1, "hat": 1}',
       'word_freq("It\'s it\'s IT") == {"it": 3, "s": 2}',
       'word_freq("") == {}',
       'word_freq("one,two;;two  ONE") == {"one": 2, "two": 2}'],
      ['word_freq("the cat and the hat") == {"the": 2, "cat": 1, "and": 1, "hat": 1}',
       'word_freq("It\'s it\'s IT") == {"it": 3, "s": 2}',
       'word_freq("") == {}',
       'word_freq("one,two;;two  ONE") == {"one": 2, "two": 2}']),
    T("top_k",
      "The k keys with the highest counts, highest first; ties in alphabetical order.",
      "def top_k(counts: dict[str, int], k: int) -> list[str]",
      "def top_k(counts: dict[str, int], k: int) -> list[str]",
      ['top_k({"a": 2, "b": 5, "c": 2, "d": 1}, 3) == ["b", "a", "c"]', 'top_k({"x": 1}, 5) == ["x"]', 'top_k({}, 2) == []'],
      ['top_k({"a": 2, "b": 5, "c": 2, "d": 1}, 3) == ["b", "a", "c"]', 'top_k({"x": 1}, 5) == ["x"]', 'top_k({}, 2) == []']),
    T("parse_kv",
      'Parse "key=123" (spaces around the key and the number are allowed). Errors: no "=" in the line, an empty key, or a value that is not an integer.',
      "def parse_kv(line: str) -> Result[tuple[str, int]]",
      "def parse_kv(line: str) -> tuple[str, int]",
      ['parse_kv("port=8080") == Ok(("port", 8080))', 'parse_kv("  retries =  3 ") == Ok(("retries", 3))', 'parse_kv("x=-5") == Ok(("x", -5))',
       'parse_kv("novalue").is_err()', 'parse_kv("=4").is_err()', 'parse_kv("a=b").is_err()'],
      ['parse_kv("port=8080") == ("port", 8080)', 'parse_kv("  retries =  3 ") == ("retries", 3)', 'parse_kv("x=-5") == ("x", -5)',
       'raises(lambda: parse_kv("novalue"))', 'raises(lambda: parse_kv("=4"))', 'raises(lambda: parse_kv("a=b"))']),
    T("median",
      "The median of the numbers (mean of the two middle ones for an even count); None for an empty list. The input list must not be modified.",
      "def median(xs: list[float]) -> float?",
      "def median(xs: list[float]) -> float | None",
      ['median([3.0, 1.0, 2.0]) == 2.0', 'median([4.0, 1.0, 3.0, 2.0]) == 2.5', 'median([7.5]) == 7.5', 'median([]) == None'],
      ['median([3.0, 1.0, 2.0]) == 2.0', 'median([4.0, 1.0, 3.0, 2.0]) == 2.5', 'median([7.5]) == 7.5', 'median([]) is None'],
      py_hidden=['unchanged(median, [3.0, 1.0, 2.0])']),
    T("rle",
      "Run-length encode: each run of a repeated character becomes the character followed by the run length.",
      "def rle(s: str) -> str", "def rle(s: str) -> str",
      ['rle("aaabcc") == "a3b1c2"', 'rle("") == ""', 'rle("z") == "z1"', 'rle("aabbaa") == "a2b2a2"'],
      ['rle("aaabcc") == "a3b1c2"', 'rle("") == ""', 'rle("z") == "z1"', 'rle("aabbaa") == "a2b2a2"']),
    T("roman",
      "Roman numeral for 1 <= n <= 3999.",
      "def roman(n: int) -> str", "def roman(n: int) -> str",
      ['roman(1) == "I"', 'roman(4) == "IV"', 'roman(9) == "IX"', 'roman(14) == "XIV"', 'roman(1994) == "MCMXCIV"', 'roman(3888) == "MMMDCCCLXXXVIII"'],
      ['roman(1) == "I"', 'roman(4) == "IV"', 'roman(9) == "IX"', 'roman(14) == "XIV"', 'roman(1994) == "MCMXCIV"', 'roman(3888) == "MMMDCCCLXXXVIII"']),
    T("balanced",
      "True when every bracket ( [ { is closed by the matching bracket in the right order. Other characters are ignored.",
      "def balanced(src: str) -> bool", "def balanced(src: str) -> bool",
      ['balanced("f(a[1], {b: (c)})")', 'balanced("")', 'not balanced("(]")', 'not balanced("((")', 'not balanced(")(")'],
      ['balanced("f(a[1], {b: (c)})")', 'balanced("")', 'not balanced("(]")', 'not balanced("((")', 'not balanced(")(")']),
    T("invoice_total",
      "Sum of price * qty over the items, plus tax (tax_rate is a fraction such as 0.2), rounded to 2 decimals.",
      "def invoice_total(items: list[Item], tax_rate: float) -> float",
      "def invoice_total(items: list[Item], tax_rate: float) -> float",
      ['invoice_total([Item("pen", 1.5, 4), Item("book", 12.25, 1)], 0.2) == 21.9', 'invoice_total([], 0.5) == 0.0', 'invoice_total([Item("x", 0.333, 3)], 0.0) == 1.0'],
      ['invoice_total([Item("pen", 1.5, 4), Item("book", 12.25, 1)], 0.2) == 21.9', 'invoice_total([], 0.5) == 0.0', 'invoice_total([Item("x", 0.333, 3)], 0.0) == 1.0']),
    T("with_discount",
      "A new list in which every item costing more than 10.0 has its price reduced by `percent` percent. Cheaper items are unchanged. Order is preserved. The input must not be modified.",
      "def with_discount(items: list[Item], percent: float) -> list[Item]",
      "def with_discount(items: list[Item], percent: float) -> list[Item]",
      ['with_discount([Item("a", 20.0, 1), Item("b", 5.0, 2)], 25.0) == [Item("a", 15.0, 1), Item("b", 5.0, 2)]', 'with_discount([], 10.0) == []',
       '[i.price for i in with_discount([Item("c", 100.0, 1)], 0.0)] == [100.0]'],
      ['with_discount([Item("a", 20.0, 1), Item("b", 5.0, 2)], 25.0) == [Item("a", 15.0, 1), Item("b", 5.0, 2)]', 'with_discount([], 10.0) == []',
       '[i.price for i in with_discount([Item("c", 100.0, 1)], 0.0)] == [100.0]'],
      iris_hidden=['items = [Item("a", 20.0, 1), Item("b", 5.0, 2)]', 'out = with_discount(items, 50.0)', 'assert items == [Item("a", 20.0, 1), Item("b", 5.0, 2)]', 'assert out[0].price == 10.0'],
      py_hidden=['unchanged(with_discount, [Item("a", 20.0, 1), Item("b", 5.0, 2)], 50.0)']),
    T("evaluate",
      "Evaluate the arithmetic expression tree.",
      "def evaluate(e: Expr) -> float", "def evaluate(e: Expr) -> float",
      ['evaluate(Expr.Num(2.5)) == 2.5', 'evaluate(Expr.Add(Expr.Num(1.0), Expr.Mul(Expr.Num(2.0), Expr.Num(3.0)))) == 7.0',
       'evaluate(Expr.Neg(Expr.Add(Expr.Num(1.0), Expr.Num(1.0)))) == -2.0'],
      ['evaluate(Num(2.5)) == 2.5', 'evaluate(Add(Num(1.0), Mul(Num(2.0), Num(3.0)))) == 7.0', 'evaluate(Neg(Add(Num(1.0), Num(1.0)))) == -2.0']),
    T("merge_intervals",
      "Merge overlapping or touching closed intervals; the result is sorted by start.",
      "def merge_intervals(xs: list[tuple[int, int]]) -> list[tuple[int, int]]",
      "def merge_intervals(xs: list[tuple[int, int]]) -> list[tuple[int, int]]",
      ['merge_intervals([(1, 3), (2, 6), (8, 10), (15, 18)]) == [(1, 6), (8, 10), (15, 18)]', 'merge_intervals([(5, 7), (1, 2), (2, 4)]) == [(1, 4), (5, 7)]',
       'merge_intervals([]) == []', 'merge_intervals([(1, 10), (2, 3)]) == [(1, 10)]'],
      ['merge_intervals([(1, 3), (2, 6), (8, 10), (15, 18)]) == [(1, 6), (8, 10), (15, 18)]', 'merge_intervals([(5, 7), (1, 2), (2, 4)]) == [(1, 4), (5, 7)]',
       'merge_intervals([]) == []', 'merge_intervals([(1, 10), (2, 3)]) == [(1, 10)]']),
    T("matrix_mul",
      "Matrix product a x b. Error when the number of columns of a differs from the number of rows of b.",
      "def matrix_mul(a: list[list[int]], b: list[list[int]]) -> Result[list[list[int]]]",
      "def matrix_mul(a: list[list[int]], b: list[list[int]]) -> list[list[int]]",
      ['matrix_mul([[1, 2], [3, 4]], [[5, 6], [7, 8]]) == Ok([[19, 22], [43, 50]])', 'matrix_mul([[1, 2, 3]], [[1], [2], [3]]) == Ok([[14]])', 'matrix_mul([[1, 2]], [[1, 2]]).is_err()'],
      ['matrix_mul([[1, 2], [3, 4]], [[5, 6], [7, 8]]) == [[19, 22], [43, 50]]', 'matrix_mul([[1, 2, 3]], [[1], [2], [3]]) == [[14]]', 'raises(lambda: matrix_mul([[1, 2]], [[1, 2]]))']),

    # ---------------------------------------------------------------- hard tier (hidden checks)
    T("calc",
      "Evaluate an arithmetic expression: decimal numbers, + - * /, parentheses, unary minus, any amount of spaces. Usual precedence, left to right. "
      "Errors: an empty or malformed expression, an unknown character, division by zero.",
      "def calc(src: str) -> Result[float]", "def calc(src: str) -> float",
      ['calc("1 + 2 * 3") == Ok(7.0)', 'calc("(1 + 2) * 3") == Ok(9.0)', 'calc("2 *").is_err()'],
      ['calc("1 + 2 * 3") == 7.0', 'calc("(1 + 2) * 3") == 9.0', 'raises(lambda: calc("2 *"))'],
      ['assert calc("-(2 + 3) * 2") == Ok(-10.0)', 'assert calc("8 / 4 / 2") == Ok(1.0)', 'assert calc("2 - 3 - 4") == Ok(-5.0)', 'assert calc("1.5 * 4") == Ok(6.0)',
       'assert calc("3 + -2") == Ok(1.0)', 'assert calc("((7))") == Ok(7.0)', 'assert calc("2 * (3 + 4) - 5 / (1 + 1)") == Ok(11.5)', 'assert calc("1 / 0").is_err()',
       'assert calc("").is_err()', 'assert calc("(1 + 2").is_err()', 'assert calc("1 2").is_err()', 'assert calc("1 + a").is_err()', 'assert calc("1 + 2)").is_err()'],
      ['calc("-(2 + 3) * 2") == -10.0', 'calc("8 / 4 / 2") == 1.0', 'calc("2 - 3 - 4") == -5.0', 'calc("1.5 * 4") == 6.0', 'calc("3 + -2") == 1.0', 'calc("((7))") == 7.0',
       'calc("2 * (3 + 4) - 5 / (1 + 1)") == 11.5', 'raises(lambda: calc("1 / 0"))', 'raises(lambda: calc(""))', 'raises(lambda: calc("(1 + 2"))', 'raises(lambda: calc("1 2"))',
       'raises(lambda: calc("1 + a"))', 'raises(lambda: calc("1 + 2)"))'],
      tier="hard"),
    T("topo_sort",
      "`deps` maps an item to the items that must come before it. Return every item mentioned (as a key or as a dependency) exactly once, "
      "each after all of its dependencies; whenever several items are ready, the alphabetically smallest comes first. Error when there is a cycle.",
      "def topo_sort(deps: dict[str, list[str]]) -> Result[list[str]]", "def topo_sort(deps: dict[str, list[str]]) -> list[str]",
      ['topo_sort({"b": ["a"], "c": ["b"]}) == Ok(["a", "b", "c"])', 'topo_sort({"a": ["a"]}).is_err()'],
      ['topo_sort({"b": ["a"], "c": ["b"]}) == ["a", "b", "c"]', 'raises(lambda: topo_sort({"a": ["a"]}))'],
      ['empty: dict[str, list[str]] = {}', 'none: list[str] = []', 'assert topo_sort(empty) == Ok(none)', 'assert topo_sort({"z": none, "a": none}) == Ok(["a", "z"])',
       'assert topo_sort({"c": ["a", "b"], "b": none, "a": none}) == Ok(["a", "b", "c"])', 'assert topo_sort({"a": ["z"], "b": none}) == Ok(["b", "z", "a"])',
       'assert topo_sort({"a": ["b"], "b": ["c"], "c": ["a"]}).is_err()', 'assert topo_sort({"x": ["y"], "y": none}) == Ok(["y", "x"])',
       'assert topo_sort({"b": ["a", "a"]}) == Ok(["a", "b"])', 'assert topo_sort({"d": ["c"], "c": none, "a": ["d"], "b": none}) == Ok(["b", "c", "d", "a"])',
       'assert topo_sort({"a": ["b"], "b": ["a"], "c": none}).is_err()'],
      ['topo_sort({}) == []', 'topo_sort({"z": [], "a": []}) == ["a", "z"]', 'topo_sort({"c": ["a", "b"], "b": [], "a": []}) == ["a", "b", "c"]',
       'topo_sort({"a": ["z"], "b": []}) == ["b", "z", "a"]', 'raises(lambda: topo_sort({"a": ["b"], "b": ["c"], "c": ["a"]}))', 'topo_sort({"x": ["y"], "y": []}) == ["y", "x"]',
       'topo_sort({"b": ["a", "a"]}) == ["a", "b"]', 'topo_sort({"d": ["c"], "c": [], "a": ["d"], "b": []}) == ["b", "c", "d", "a"]',
       'raises(lambda: topo_sort({"a": ["b"], "b": ["a"], "c": []}))'],
      tier="hard"),
    T("apply_ops",
      "Return the stock after applying the operations in order. Adding increases a quantity (creating the sku if needed). Removing decreases it: "
      "error when the sku is missing or has too little; an sku that reaches 0 is deleted. Rename moves a quantity from `old` to `new`: error when `old` "
      "is missing or `new` already exists. The `stock` passed in must not be modified, whether or not an error occurs.",
      "def apply_ops(stock: dict[str, int], ops: list[Op]) -> Result[dict[str, int]]", "def apply_ops(stock: dict[str, int], ops: list[Op]) -> dict[str, int]",
      ['apply_ops({"nut": 5}, [Op.Add("bolt", 2), Op.Remove("nut", 5)]) == Ok({"bolt": 2})', 'apply_ops({"nut": 1}, [Op.Remove("nut", 2)]).is_err()'],
      ['apply_ops({"nut": 5}, [AddStock("bolt", 2), RemoveStock("nut", 5)]) == {"bolt": 2}', 'raises(lambda: apply_ops({"nut": 1}, [RemoveStock("nut", 2)]))'],
      ['stock = {"nut": 5, "bolt": 1}', 'noops: list[Op] = []', 'assert apply_ops(stock, noops) == Ok({"nut": 5, "bolt": 1})',
       'assert apply_ops(stock, [Op.Add("nut", 1), Op.Rename("bolt", "screw")]) == Ok({"nut": 6, "screw": 1})', 'assert stock == {"nut": 5, "bolt": 1}',
       'assert apply_ops(stock, [Op.Add("nut", 1), Op.Remove("gear", 1)]).is_err()', 'assert stock == {"nut": 5, "bolt": 1}',
       'assert apply_ops(stock, [Op.Rename("nut", "bolt")]).is_err()', 'assert apply_ops(stock, [Op.Rename("gear", "cog")]).is_err()',
       'assert apply_ops(stock, [Op.Remove("nut", 2)]) == Ok({"nut": 3, "bolt": 1})', 'assert apply_ops(stock, [Op.Remove("bolt", 1), Op.Rename("nut", "bolt")]) == Ok({"bolt": 5})',
       'assert apply_ops(stock, [Op.Remove("bolt", 1), Op.Remove("bolt", 1)]).is_err()', 'assert stock == {"nut": 5, "bolt": 1}'],
      ['apply_ops({"nut": 5, "bolt": 1}, []) == {"nut": 5, "bolt": 1}',
       'apply_ops({"nut": 5, "bolt": 1}, [AddStock("nut", 1), Rename("bolt", "screw")]) == {"nut": 6, "screw": 1}',
       'unchanged(apply_ops, {"nut": 5, "bolt": 1}, [AddStock("nut", 1), Rename("bolt", "screw")])',
       'raises(lambda: apply_ops({"nut": 5, "bolt": 1}, [AddStock("nut", 1), RemoveStock("gear", 1)]))',
       'unchanged(apply_ops, {"nut": 5, "bolt": 1}, [AddStock("nut", 1), RemoveStock("gear", 1)])',
       'raises(lambda: apply_ops({"nut": 5, "bolt": 1}, [Rename("nut", "bolt")]))', 'raises(lambda: apply_ops({"nut": 5, "bolt": 1}, [Rename("gear", "cog")]))',
       'apply_ops({"nut": 5, "bolt": 1}, [RemoveStock("nut", 2)]) == {"nut": 3, "bolt": 1}',
       'apply_ops({"nut": 5, "bolt": 1}, [RemoveStock("bolt", 1), Rename("nut", "bolt")]) == {"bolt": 5}',
       'raises(lambda: apply_ops({"nut": 5, "bolt": 1}, [RemoveStock("bolt", 1), RemoveStock("bolt", 1)]))',
       'unchanged(apply_ops, {"nut": 5, "bolt": 1}, [RemoveStock("bolt", 1), RemoveStock("bolt", 1)])'],
      tier="hard"),
    T("parse_csv_line",
      'Split one CSV line into fields at commas. A field that starts with a double quote runs to the closing double quote; inside it commas are ordinary '
      'characters and two double quotes ("") stand for one. A double quote that is not at the start of a field is an ordinary character. Unquoted fields '
      'are kept exactly as written (no trimming). The empty line is one empty field. Errors: a quoted field that is never closed, or anything other than a '
      'comma or the end of the line after a closing quote.',
      "def parse_csv_line(line: str) -> Result[list[str]]", "def parse_csv_line(line: str) -> list[str]",
      ['parse_csv_line("a,b,c") == Ok(["a", "b", "c"])', "parse_csv_line('a,\"b,c\",d') == Ok([\"a\", \"b,c\", \"d\"])", "parse_csv_line('\"abc').is_err()"],
      ['parse_csv_line("a,b,c") == ["a", "b", "c"]', "parse_csv_line('a,\"b,c\",d') == [\"a\", \"b,c\", \"d\"]", "raises(lambda: parse_csv_line('\"abc'))"],
      ["assert parse_csv_line('\"he said \"\"hi\"\"\"') == Ok(['he said \"hi\"'])", 'assert parse_csv_line("") == Ok([""])', 'assert parse_csv_line("a,,b") == Ok(["a", "", "b"])',
       "assert parse_csv_line('\"a\"b,c').is_err()", 'assert parse_csv_line(" a , b ") == Ok([" a ", " b "])', "assert parse_csv_line('\"\",x') == Ok(['', 'x'])",
       'assert parse_csv_line("a,") == Ok(["a", ""])', "assert parse_csv_line('ab\"c,d') == Ok(['ab\"c', 'd'])", "assert parse_csv_line('\"a,b').is_err()",
       "assert parse_csv_line('\"x\",\"y\"') == Ok(['x', 'y'])", "assert parse_csv_line(',') == Ok(['', ''])"],
      ["parse_csv_line('\"he said \"\"hi\"\"\"') == ['he said \"hi\"']", 'parse_csv_line("") == [""]', 'parse_csv_line("a,,b") == ["a", "", "b"]',
       "raises(lambda: parse_csv_line('\"a\"b,c'))", 'parse_csv_line(" a , b ") == [" a ", " b "]', "parse_csv_line('\"\",x') == ['', 'x']", 'parse_csv_line("a,") == ["a", ""]',
       "parse_csv_line('ab\"c,d') == ['ab\"c', 'd']", "raises(lambda: parse_csv_line('\"a,b'))", "parse_csv_line('\"x\",\"y\"') == ['x', 'y']", "parse_csv_line(',') == ['', '']"],
      tier="hard"),
    T("days_between",
      'Both arguments are dates written exactly as "YYYY-MM-DD" (four, two and two digits, year at least 1). Return the number of days from `a` to `b` '
      "(negative when `b` is earlier). Gregorian leap-year rules. Errors: text in any other format, or a date that does not exist.",
      "def days_between(a: str, b: str) -> Result[int]", "def days_between(a: str, b: str) -> int",
      ['days_between("2024-01-01", "2024-03-01") == Ok(60)', 'days_between("2023-02-29", "2023-03-01").is_err()'],
      ['days_between("2024-01-01", "2024-03-01") == 60', 'raises(lambda: days_between("2023-02-29", "2023-03-01"))'],
      ['assert days_between("2023-01-01", "2023-03-01") == Ok(59)', 'assert days_between("2024-03-01", "2024-01-01") == Ok(-60)', 'assert days_between("2024-05-05", "2024-05-05") == Ok(0)',
       'assert days_between("1900-02-28", "1900-03-01") == Ok(1)', 'assert days_between("2000-02-28", "2000-03-01") == Ok(2)', 'assert days_between("1999-12-31", "2000-01-01") == Ok(1)',
       'assert days_between("2020-01-01", "2021-01-01") == Ok(366)', 'assert days_between("2024-13-01", "2024-01-01").is_err()', 'assert days_between("2024-1-01", "2024-01-01").is_err()',
       'assert days_between("2024-01-01", "2024-01-32").is_err()', 'assert days_between("abcd-01-01", "2024-01-01").is_err()', 'assert days_between("2024-04-31", "2024-05-01").is_err()',
       'assert days_between("20240101", "2024-01-02").is_err()', 'assert days_between(" 2024-01-01", "2024-01-02").is_err()', 'assert days_between("2024-01-00", "2024-01-02").is_err()',
       'assert days_between("0001-01-01", "0001-12-31") == Ok(364)'],
      ['days_between("2023-01-01", "2023-03-01") == 59', 'days_between("2024-03-01", "2024-01-01") == -60', 'days_between("2024-05-05", "2024-05-05") == 0',
       'days_between("1900-02-28", "1900-03-01") == 1', 'days_between("2000-02-28", "2000-03-01") == 2', 'days_between("1999-12-31", "2000-01-01") == 1',
       'days_between("2020-01-01", "2021-01-01") == 366', 'raises(lambda: days_between("2024-13-01", "2024-01-01"))', 'raises(lambda: days_between("2024-1-01", "2024-01-01"))',
       'raises(lambda: days_between("2024-01-01", "2024-01-32"))', 'raises(lambda: days_between("abcd-01-01", "2024-01-01"))', 'raises(lambda: days_between("2024-04-31", "2024-05-01"))',
       'raises(lambda: days_between("20240101", "2024-01-02"))', 'raises(lambda: days_between(" 2024-01-01", "2024-01-02"))', 'raises(lambda: days_between("2024-01-00", "2024-01-02"))',
       'days_between("0001-01-01", "0001-12-31") == 364'],
      tier="hard"),
    T("wrap",
      "Break text into lines of at most `width` characters (width >= 1). Words are the pieces between runs of whitespace. A word longer than `width` is first cut into "
      "pieces of `width` characters (the last piece may be shorter) and the pieces are then treated as separate words. Fill each line greedily with as many words "
      "as fit, joined by single spaces. Text without words gives an empty list.",
      "def wrap(text: str, width: int) -> list[str]", "def wrap(text: str, width: int) -> list[str]",
      ['wrap("the quick brown fox", 10) == ["the quick", "brown fox"]', 'wrap("abcdefghij", 4) == ["abcd", "efgh", "ij"]'],
      ['wrap("the quick brown fox", 10) == ["the quick", "brown fox"]', 'wrap("abcdefghij", 4) == ["abcd", "efgh", "ij"]'],
      ['none: list[str] = []', 'assert wrap("", 5) == none', 'assert wrap("   ", 5) == none', 'assert wrap("abcdefghij k", 4) == ["abcd", "efgh", "ij k"]',
       'assert wrap("a  b\\tc\\nd", 3) == ["a b", "c d"]', 'assert wrap("hello", 5) == ["hello"]', 'assert wrap("aa bb cc", 5) == ["aa bb", "cc"]',
       'assert wrap("x abcdef", 3) == ["x", "abc", "def"]', 'assert wrap("a b c", 1) == ["a", "b", "c"]', 'assert wrap("  lead and trail  ", 8) == ["lead and", "trail"]'],
      ['wrap("", 5) == []', 'wrap("   ", 5) == []', 'wrap("abcdefghij k", 4) == ["abcd", "efgh", "ij k"]', 'wrap("a  b\\tc\\nd", 3) == ["a b", "c d"]', 'wrap("hello", 5) == ["hello"]',
       'wrap("aa bb cc", 5) == ["aa bb", "cc"]', 'wrap("x abcdef", 3) == ["x", "abc", "def"]', 'wrap("a b c", 1) == ["a", "b", "c"]', 'wrap("  lead and trail  ", 8) == ["lead and", "trail"]'],
      tier="hard"),
    T("shortest_path",
      "The grid is a list of rows of equal length: 'S' is the start, 'E' the end, '#' a wall, '.' open floor. Moving one cell up, down, left or right is one step. "
      "Return the number of steps on a shortest path from S to E, or None when there is no path or the grid has no S or no E.",
      "def shortest_path(grid: list[str]) -> int?", "def shortest_path(grid: list[str]) -> int | None",
      ['shortest_path(["S.E"]) == 2', 'shortest_path(["S#E"]) == None'],
      ['shortest_path(["S.E"]) == 2', 'shortest_path(["S#E"]) is None'],
      ['none: list[str] = []', 'assert shortest_path(["S..", "##.", "E.."]) == 6', 'assert shortest_path(["SE"]) == 1', 'assert shortest_path(none) == None', 'assert shortest_path(["..."]) == None',
       'assert shortest_path(["S.#", "#..", "E#."]) == None', 'assert shortest_path(["S...", "###.", "E..."]) == 8', 'assert shortest_path(["E", ".", "S"]) == 2',
       'assert shortest_path(["S.."]) == None', 'assert shortest_path(["..E", "...", "S.."]) == 4'],
      ['shortest_path(["S..", "##.", "E.."]) == 6', 'shortest_path(["SE"]) == 1', 'shortest_path([]) is None', 'shortest_path(["..."]) is None', 'shortest_path(["S.#", "#..", "E#."]) is None',
       'shortest_path(["S...", "###.", "E..."]) == 8', 'shortest_path(["E", ".", "S"]) == 2', 'shortest_path(["S.."]) is None', 'shortest_path(["..E", "...", "S.."]) == 4'],
      tier="hard"),
    T("format_table",
      'Render rows of cells as text. Rows may have different lengths; missing cells count as empty. Every column is as wide as its longest cell; cells are padded '
      'with spaces on the right, columns are joined with " | ", then trailing spaces are removed from each line. Lines are joined with "\\n" (no final newline). '
      "No rows gives the empty string.",
      "def format_table(rows: list[list[str]]) -> str", "def format_table(rows: list[list[str]]) -> str",
      ['format_table([["a", "bb"], ["ccc", "d"]]) == "a   | bb\\nccc | d"', 'format_table([["x"]]) == "x"'],
      ['format_table([["a", "bb"], ["ccc", "d"]]) == "a   | bb\\nccc | d"', 'format_table([["x"]]) == "x"'],
      ['none: list[list[str]] = []', 'assert format_table(none) == ""', 'assert format_table([["a", "b", "c"], ["dd"]]) == "a  | b | c\\ndd |   |"',
       'assert format_table([["", "x"], ["yy", ""]]) == "   | x\\nyy |"', 'assert format_table([["name", "qty"], ["bolt", "12"], ["nut", "7"]]) == "name | qty\\nbolt | 12\\nnut  | 7"',
       'assert format_table([["one"], ["two", "three"]]) == "one |\\ntwo | three"'],
      ['format_table([]) == ""', 'format_table([["a", "b", "c"], ["dd"]]) == "a  | b | c\\ndd |   |"', 'format_table([["", "x"], ["yy", ""]]) == "   | x\\nyy |"',
       'format_table([["name", "qty"], ["bolt", "12"], ["nut", "7"]]) == "name | qty\\nbolt | 12\\nnut  | 7"', 'format_table([["one"], ["two", "three"]]) == "one |\\ntwo | three"'],
      tier="hard"),
    T("lru_trace",
      "Simulate a least-recently-used cache holding at most `capacity` keys (capacity >= 1) that is accessed with `keys` in order. Accessing a key that is present "
      "makes it the most recently used; accessing an absent key inserts it, first evicting the least recently used key when the cache is full. "
      "Return the evicted keys in the order they were evicted.",
      "def lru_trace(capacity: int, keys: list[str]) -> list[str]", "def lru_trace(capacity: int, keys: list[str]) -> list[str]",
      ['lru_trace(2, ["a", "b", "c"]) == ["a"]', 'lru_trace(2, ["a", "b", "a", "c"]) == ["b"]'],
      ['lru_trace(2, ["a", "b", "c"]) == ["a"]', 'lru_trace(2, ["a", "b", "a", "c"]) == ["b"]'],
      ['none: list[str] = []', 'assert lru_trace(1, ["a", "a", "b", "b", "a"]) == ["a", "b"]', 'assert lru_trace(3, ["a", "b", "c"]) == none', 'assert lru_trace(2, none) == none',
       'assert lru_trace(2, ["a", "b", "c", "a", "b"]) == ["a", "b", "c"]', 'assert lru_trace(3, ["a", "b", "c", "a", "d", "b", "e"]) == ["b", "c", "a"]'],
      ['lru_trace(1, ["a", "a", "b", "b", "a"]) == ["a", "b"]', 'lru_trace(3, ["a", "b", "c"]) == []', 'lru_trace(2, []) == []', 'lru_trace(2, ["a", "b", "c", "a", "b"]) == ["a", "b", "c"]',
       'lru_trace(3, ["a", "b", "c", "a", "d", "b", "e"]) == ["b", "c", "a"]'],
      tier="hard"),
    T("region_stats",
      "Group the sales by region. For each region: `total` is the sum of the amounts rounded to 2 decimals, `units` the sum of the units, and `average` the "
      "(unrounded) total divided by the units, rounded to 2 decimals, or 0.0 when the units are 0.",
      "def region_stats(sales: list[Sale]) -> dict[str, Stats]", "def region_stats(sales: list[Sale]) -> dict[str, Stats]",
      ['region_stats([Sale("eu", 10.0, 2), Sale("us", 5.5, 1), Sale("eu", 2.5, 3)]) == {"eu": Stats(12.5, 5, 2.5), "us": Stats(5.5, 1, 5.5)}'],
      ['region_stats([Sale("eu", 10.0, 2), Sale("us", 5.5, 1), Sale("eu", 2.5, 3)]) == {"eu": Stats(12.5, 5, 2.5), "us": Stats(5.5, 1, 5.5)}'],
      ['none: list[Sale] = []', 'empty: dict[str, Stats] = {}', 'assert region_stats(none) == empty', 'assert region_stats([Sale("x", 3.0, 0)]) == {"x": Stats(3.0, 0, 0.0)}',
       'assert region_stats([Sale("a", 0.1, 3), Sale("a", 0.2, 0)]) == {"a": Stats(0.3, 3, 0.1)}', 'assert region_stats([Sale("a", 10.0, 3)]) == {"a": Stats(10.0, 3, 3.33)}',
       'assert region_stats([Sale("b", 1.0, 1), Sale("a", 2.0, 1), Sale("b", 1.0, 1)]) == {"a": Stats(2.0, 1, 2.0), "b": Stats(2.0, 2, 1.0)}'],
      ['region_stats([]) == {}', 'region_stats([Sale("x", 3.0, 0)]) == {"x": Stats(3.0, 0, 0.0)}', 'region_stats([Sale("a", 0.1, 3), Sale("a", 0.2, 0)]) == {"a": Stats(0.3, 3, 0.1)}',
       'region_stats([Sale("a", 10.0, 3)]) == {"a": Stats(10.0, 3, 3.33)}',
       'region_stats([Sale("b", 1.0, 1), Sale("a", 2.0, 1), Sale("b", 1.0, 1)]) == {"a": Stats(2.0, 1, 2.0), "b": Stats(2.0, 2, 1.0)}'],
      tier="hard"),
]


# The large tier lives in its own file.
from tasks_large import LARGE, IRIS_HEADER_LARGE, PY_HEADER_LARGE  # noqa: E402

TASKS += LARGE
IRIS_HEADER += chr(10) + IRIS_HEADER_LARGE
PY_HEADER += PY_HEADER_LARGE
