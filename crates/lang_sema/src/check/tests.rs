use super::*;
use lang_diag::SourceMap;

fn check_text(text: &str) -> (Option<hir::Program>, Vec<&'static str>) {
    let (program, found) = check_messages(text);
    (program, found.into_iter().map(|(code, _)| code).collect())
}

fn check_messages(text: &str) -> (Option<hir::Program>, Vec<(&'static str, String)>) {
    let mut sources = SourceMap::default();
    let file = sources.add("test.src", text);
    let mut diags = Diagnostics::default();
    let tokens = lang_syntax::lex(file, text, &mut diags);
    let module = lang_syntax::parse(&tokens, &mut diags);
    assert!(!diags.has_errors(), "test program does not parse");
    let program = check(&module, &mut sources, "test", &mut diags);
    (program, diags.sorted().iter().map(|d| (d.code, d.message.clone())).collect())
}

fn ok(text: &str) -> hir::Program {
    let (program, found) = check_messages(text);
    assert!(found.is_empty(), "unexpected diagnostics {found:?}");
    program.unwrap()
}

fn errors(text: &str) -> Vec<&'static str> {
    check_text(text).1
}

#[test]
fn hello_world_checks() {
    let program = ok("def main():\n    print(\"Hello, world!\")\n");
    assert_eq!(program.functions[program.entry.0].name, "main");
}

#[test]
fn locals_take_the_type_of_their_first_assignment() {
    ok("def main():\n    x = 1\n    x = x + 2\n    print(x)\n");
    assert_eq!(errors("def main():\n    x = 1\n    x = \"one\"\n    print(x)\n"), [codes::TYPE_MISMATCH]);
}

#[test]
fn definite_assignment_follows_branches() {
    ok(
        "def f(c: bool):\n    if c:\n        x = 1\n    else:\n        x = 2\n    print(x)\n\ndef main():\n    f(True)\n",
    );
    assert_eq!(
        errors("def f(c: bool):\n    if c:\n        x = 1\n    print(x)\n\ndef main():\n    f(True)\n"),
        [codes::USED_BEFORE_ASSIGNED]
    );
    ok(
        "def f(c: bool):\n    if c:\n        x = 1\n    else:\n        return\n    print(x)\n\ndef main():\n    f(True)\n",
    );
    assert_eq!(
        errors("def main():\n    for i in range(3):\n        last = i\n    print(last)\n"),
        [codes::USED_BEFORE_ASSIGNED]
    );
}

#[test]
fn missing_return_understands_branches_and_infinite_loops() {
    ok(
        "def f(c: bool) -> int:\n    if c:\n        return 1\n    else:\n        return 2\n\ndef main():\n    print(f(True))\n",
    );
    ok("def f() -> int:\n    while True:\n        return 1\n\ndef main():\n    print(f())\n");
    assert_eq!(
        errors("def f(c: bool) -> int:\n    if c:\n        return 1\n\ndef main():\n    print(f(True))\n"),
        [codes::MISSING_RETURN]
    );
    ok("def f() -> int:\n    panic(\"no\")\n\ndef main():\n    print(f())\n");
}

#[test]
fn int_literals_adapt_to_float() {
    ok("def main():\n    x = 2.5\n    y = x * 2\n    z: float = 1\n    print(y + z, 1 + x)\n");
    assert_eq!(errors("def main():\n    n = 2\n    x = 2.5\n    print(n * x)\n"), [codes::BAD_OPERANDS]);
}

#[test]
fn structs_and_methods() {
    ok("\
struct Point:
    x: int
    y: int = 0

impl Point:
    def origin() -> Point:
        return Point(0, 0)

    def moved(self, dx: int) -> Point:
        return Point(x=self.x + dx, y=self.y)

def main():
    p = Point.origin().moved(3)
    p.y = 4
    print(p.x, p.y)
");
    assert_eq!(errors("struct P:\n    x: int\n\ndef main():\n    p = P()\n    print(p.x)\n"), [codes::MISSING_FIELD]);
    assert_eq!(errors("struct P:\n    x: int\n\ndef main():\n    p = P(1)\n    print(p.z)\n"), [codes::NO_SUCH_MEMBER]);
}

#[test]
fn collections_and_options() {
    ok("\
def main():
    words = [\"a\", \"b\"]
    counts: dict[str, int] = {}
    for w in words:
        counts[w] = counts.get_or(w, 0) + 1
    first: str? = None
    if len(words) > 0:
        first = words[0]
    for k, v in counts.items():
        print(k, v, first.unwrap_or(\"\"))
    pair = (1, \"x\")
    n, s = pair
    print(n, s, pair[1])
");
    assert_eq!(errors("def main():\n    xs = []\n    print(xs)\n"), [codes::CANNOT_INFER]);
    assert_eq!(errors("def main():\n    d: dict[float, int] = {}\n    print(d)\n"), [codes::UNHASHABLE_KEY]);
}

#[test]
fn lambdas_take_their_types_from_an_optional_function() {
    ok("\
def pick(allow: (def(str) -> bool)? = None) -> bool:
    match allow:
        case Some(f):
            return f(\"x\")
        case None:
            return False

def main():
    print(pick(allow=lambda s: s == \"x\"), pick())
    later: (def(int) -> int)? = None
    later = lambda n: n + 1
    print(later.unwrap()(1))
");
    assert_eq!(errors("def main():\n    f: int? = lambda n: n\n    print(f)\n"), [codes::CANNOT_INFER]);
}

#[test]
fn conditions_must_be_bool() {
    assert_eq!(errors("def main():\n    n = 1\n    if n:\n        print(n)\n"), [codes::NOT_BOOL]);
}

#[test]
fn errors_do_not_cascade() {
    assert_eq!(errors("def main():\n    x = undefined\n    y = x + 1\n    print(y + x)\n"), [codes::UNKNOWN_NAME]);
}

#[test]
fn format_specs_are_checked() {
    ok("def main():\n    x = 3.14159\n    print(f\"{x:.2f} {1:>4}\")\n");
    assert_eq!(errors("def main():\n    print(f\"{'a':.2f}\")\n"), [codes::BAD_FORMAT_SPEC]);
}

const SHAPES: &str = "\
trait Shape:
    def area(self) -> float
    def name(self) -> str

    def describe(self) -> str:
        return f\"{self.name()} with area {self.area():.1f}\"

struct Circle:
    radius: float

impl Shape for Circle:
    def area(self) -> float:
        return 3.0 * self.radius * self.radius

    def name(self) -> str:
        return \"circle\"

def total(shapes: list[Shape]) -> float:
    sum = 0.0
    for s in shapes:
        sum += s.area()
    return sum
";

#[test]
fn traits_defaults_and_trait_objects() {
    let program =
        ok(&format!("{SHAPES}\ndef main():\n    c = Circle(1.0)\n    print(c.describe(), total([c, Circle(2.0)]))\n"));
    // The default `describe` is copied into Circle's implementation.
    assert!(program.functions.iter().any(|f| f.name == "Circle.describe"));
    assert_eq!(
        errors(&format!(
            "{SHAPES}\nstruct Square:\n    side: float\n\nimpl Shape for Square:\n    def area(self) -> float:\n        return self.side\n\ndef main():\n    print(1)\n"
        )),
        [codes::BAD_IMPL]
    );
    assert_eq!(
        errors(&format!(
            "{SHAPES}\nstruct Square:\n    side: float\n\nimpl Shape for Square:\n    def area(self) -> int:\n        return 1\n\n    def name(self) -> str:\n        return \"s\"\n\ndef main():\n    print(1)\n"
        )),
        [codes::BAD_IMPL]
    );
    // A default method can only use the trait's own methods on `self`.
    assert_eq!(
        errors(
            "trait T:\n    def f(self) -> int\n\n    def g(self) -> int:\n        return self.missing\n\ndef main():\n    print(1)\n"
        ),
        [codes::NO_SUCH_MEMBER]
    );
    assert_eq!(errors("def f(x: Eq):\n    print(1)\n\ndef main():\n    print(1)\n"), [codes::NOT_OBJECT_SAFE]);
}

#[test]
fn enums_and_match() {
    ok("\
@derive(Eq, Display)
enum Shape:
    Circle(radius: float)
    Square(side: float)
    Empty

def area(s: Shape) -> float:
    match s:
        case Circle(r):
            return 3.0 * r * r
        case Shape.Square(side):
            return side * side
        case Empty:
            return 0.0

def main():
    print(area(Circle(1.0)), area(Shape.Square(2.0)), area(Shape.Empty), Empty == Shape.Empty)
");
    let non_exhaustive = "\
enum Color:
    Red
    Green
    Blue

def main():
    c = Color.Red
    match c:
        case Red:
            print(1)
        case Green:
            print(2)
";
    assert_eq!(errors(non_exhaustive), [codes::NON_EXHAUSTIVE]);
    let unreachable = "def main():\n    x = 3\n    match x:\n        case _:\n            print(1)\n        case 3:\n            print(2)\n";
    assert_eq!(errors(unreachable), [codes::UNREACHABLE_CASE]);
    ok(
        "def main():\n    x: int? = 3\n    match x:\n        case Some(n) if n > 2:\n            print(n)\n        case Some(_) | None:\n            print(0)\n",
    );
    assert_eq!(
        errors("def main():\n    b = True\n    match b:\n        case True:\n            print(1)\n"),
        [codes::NON_EXHAUSTIVE]
    );
}

#[test]
fn results_and_question_mark() {
    ok("\
struct NotFound:
    what: str

impl Error for NotFound:
    def message(self) -> str:
        return self.what + \" not found\"

def find(id: int) -> Result[int]:
    if id < 0:
        return Err(NotFound(\"user\"))
    return id * 2

def total(a: str, b: str) -> Result[int]:
    return int.parse(a)? + int.parse(b)? + find(1)?

def main():
    match total(\"1\", \"2\"):
        case Ok(n):
            print(n)
        case Err(e):
            print(e.message())
    _ = find(3)
");
    assert_eq!(errors("def f() -> Result[int]:\n    return 1\n\ndef main():\n    f()\n"), [codes::UNUSED_RESULT]);
    ok(
        "def save(n: int) -> Result[None]:\n    if n < 0:\n        return\n    print(n)\n\ndef main():\n    _ = save(1)\n",
    );
    assert_eq!(errors("def main():\n    n = int.parse(\"1\")?\n    print(n)\n"), [codes::BAD_TRY]);
}

#[test]
fn derives_and_frozen() {
    ok(
        "@derive(Eq, Hash, Display, Copy)\nstruct P:\n    x: int\n\ndef main():\n    d = {P(1): \"a\"}\n    print(d[P(1)], P(1) == P(1), P(2).copy())\n",
    );
    assert_eq!(
        errors("@derive(Hash)\nstruct P:\n    x: int\n\ndef main():\n    print(1)\n"),
        [codes::MISSING_REQUIRED_TRAIT]
    );
    assert_eq!(
        errors("@frozen\nstruct P:\n    x: int\n\ndef main():\n    p = P(1)\n    p.x = 2\n"),
        [codes::FROZEN_FIELD]
    );
    assert_eq!(errors("struct P:\n    x: int\n\ndef main():\n    print(P(1) == P(1))\n"), [codes::BAD_OPERANDS]);
}

#[test]
fn number_traits_give_operators() {
    ok("\
struct Money:
    cents: int

impl AddNumber for Money:
    def add(self, other: Money) -> Money:
        return Money(self.cents + other.cents)

def main():
    total = Money(5) + Money(7)
    print(total.cents)
");
}

#[test]
fn suggestions() {
    assert_eq!(closest("prnt", ["print", "main"].into_iter()), Some("print"));
    assert_eq!(closest("xyz", ["print"].into_iter()), None);
    // A swapped pair is one change, and case does not count.
    assert_eq!(closest("nmae", ["name", "age"].into_iter()), Some("name"));
    assert_eq!(closest("Strr", ["str", "int"].into_iter()), Some("str"));
    assert_eq!(closest("Name", ["name"].into_iter()), Some("name"));
    assert_eq!(edit_distance("kitten", "sitting"), 3);
}

// ---- Fang dialect: `@route` and `css` literals -----------------------------------------------

fn fang(text: &str) -> (Option<hir::Program>, Vec<(&'static str, String)>) {
    let mut sources = SourceMap::default();
    let file = sources.add("test.src", text);
    let mut diags = Diagnostics::default();
    let tokens = lang_syntax::lex_with_lambda_holes(file, text, &mut diags);
    let module = lang_syntax::parse_with_css(&tokens, &mut diags);
    assert!(!diags.has_errors(), "test program does not parse");
    let inputs = [ModuleInput { name: "test".into(), ast: &module, stdlib: false }];
    let program = check_program_in(&inputs, &mut sources, &mut diags, "main", Dialect::Fang);
    (program, diags.sorted().iter().map(|d| (d.code, d.message.clone())).collect())
}

const PAGE: &str = "impl Page:\n    def render(self) -> Html:\n        return f\"<p>x</p>\"\n\ndef main():\n    pass\n";

#[test]
fn component_routes_are_listed_with_how_their_fields_are_bound() {
    let source = format!(
        "@route(\"/p/{{id}}\")\n@component\nstruct Page:\n    id: int\n    tab: str = \"view\"\n    q: str?\n    priv n: int = 0\n\n{PAGE}"
    );
    let (program, found) = fang(&source);
    assert!(found.is_empty(), "{found:?}");
    let routes = program.unwrap().routes;
    use hir::RouteField::{Default, Path, Query};
    assert_eq!(routes[0].path, "/p/{id}");
    // The last is the `children` field every component has.
    assert_eq!(routes[0].fields, [Path, Query, Query, Default, Default]);
}

#[test]
fn component_route_errors() {
    for (path, fields, code) in [
        ("/p/{id}", "    name: str = \"\"", codes::ROUTE_FIELD),
        ("/p/{id}", "    priv id: int = 0", codes::ROUTE_FIELD),
        ("/p/{id}", "    id: list[int]", codes::BAD_ROUTE),
        ("/p", "    id: int", codes::BAD_ROUTE),
        ("p", "    id: int = 0", codes::BAD_ROUTE),
    ] {
        let (_, found) = fang(&format!("@route({path:?})\n@component\nstruct Page:\n{fields}\n\n{PAGE}"));
        assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), [code], "{path} {fields}: {found:?}");
    }
}

#[test]
fn component_routes_that_are_prerendered() {
    for args in [
        "\"/p/{{n}}\", prerender=True",
        "\"*\", prerender=True",
        "\"/p\", prerender=1",
        "\"/p\", other=True",
        "\"/p\", prerender=True, prerender=True",
    ] {
        let args = args.replace("{{n}}", "{n}");
        let source = format!("@route({args})\n@component\nstruct Page:\n    n: int = 0\n\n{PAGE}");
        let (_, found) = fang(&source);
        assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), [codes::BAD_ROUTE], "{args}: {found:?}");
    }
    for (args, expected) in [("\"/p\"", false), ("\"/p\", prerender=False", false), ("\"/p\", prerender=True", true)] {
        let (program, found) = fang(&format!("@route({args})\n@component\nstruct Page:\n    n: int = 0\n\n{PAGE}"));
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(program.unwrap().routes[0].prerender, expected, "{args}");
    }
}

#[test]
fn css_literals_are_listed_with_their_text_as_written() {
    let source = "const S = css\"\"\".a { content: \"\\201C\"; }\"\"\"\n\ndef main():\n    pass\n";
    let (program, found) = fang(source);
    assert!(found.is_empty(), "{found:?}");
    let sheets = program.unwrap().stylesheets;
    assert_eq!(sheets.len(), 1);
    assert_eq!(sheets[0].text, ".a { content: \"\\201C\"; }");
    assert_eq!(&source[sheets[0].span.lo as usize..sheets[0].span.hi as usize], sheets[0].text);
}

#[test]
fn the_default_dialect_has_no_routes_on_structs_and_no_css() {
    assert_eq!(errors("@route(\"/p\")\nstruct Page:\n    n: int\n\ndef main():\n    pass\n"), [codes::BAD_ANNOTATION]);
    for text in ["const S = css\"a\"\n", "import \"./x.css\"\n"] {
        let mut sources = SourceMap::default();
        let file = sources.add("test.src", text);
        let mut diags = Diagnostics::default();
        let tokens = lang_syntax::lex(file, text, &mut diags);
        lang_syntax::parse(&tokens, &mut diags);
        assert_eq!(diags.sorted().iter().map(|d| d.code).collect::<Vec<_>>(), [codes::UNEXPECTED_TOKEN], "{text}");
    }
}

#[test]
fn an_fstring_prop_has_the_props_type() {
    let source = "@component\nstruct Card:\n    title: str\n    body: Html = f\"<i>x</i>\"\n    rows: list[Html] = []\n\n\
        impl Card:\n    def render(self) -> Html:\n        return f\"<p>{self.title}{self.body}{self.rows}</p>\"\n\n\
        @component\nstruct Page:\n    n: int = 1\n\nimpl Page:\n    def render(self) -> Html:\n        \
        return f\"\"\"<Card key={f'k{self.n}'} title={f'n {self.n}'} body={f'<b>{self.n}</b>'} \
        rows={[f'<i key={x}>{x}</i>' for x in [1]]} />\"\"\"\n\ndef main():\n    pass\n";
    let (program, found) = fang(source);
    assert!(found.is_empty() && program.is_some(), "{found:?}");
}

#[test]
fn analysis_and_names_for_markup() {
    let text = format!("@component\nstruct Page:\n    title: str = \"x\"\n\n{PAGE}");
    let mut sources = SourceMap::default();
    let file = sources.add("test.src", text.clone());
    let mut diags = Diagnostics::default();
    let module = lang_syntax::parse_with_css(&lang_syntax::lex_with_lambda_holes(file, &text, &mut diags), &mut diags);
    let inputs = [ModuleInput { name: "test".into(), ast: &module, stdlib: false }];
    let (_, completions) = analyze_in(&inputs, &mut sources, &mut diags, Dialect::Fang);
    assert!(!diags.has_errors(), "{:?}", diags.sorted());
    assert!(completions.by_type["Page"].iter().any(|m| m.name == "title"));
    let names = html_names();
    assert!(names.elements["input"].contains(&"checked") && names.elements["input"].contains(&"class"));
    assert!(names.events.contains_key("click") && names.boolean.contains(&"hidden") && names.foreign.contains(&"svg"));
}

// ---- Fang dialect: `@extern(module=...)` ------------------------------------------------------

const CHART: &str = "@extern(module=\"chart.js\", name=\"Chart\")\nstruct Chart:\n    def resize_to(self, w: int)\n    @extern(name=\"toISOString\")\n    pub def iso(self) -> str\n\nimpl Chart:\n    def twice(self):\n        self.resize_to(2)\n\n";
const MAIN: &str = "\ndef main():\n    pass\n";

#[test]
fn js_externs_are_listed_with_what_they_stand_for() {
    let source = format!(
        "{CHART}struct Options:\n    n: int = 1\n    next: Options? = None\n    done: (def(str) -> bool)? = None\n\n\
         @extern(module=\"chart.js\", name=\"Chart\", new=True)\ndef chart(o: Options) -> Result[Chart]\n{MAIN}"
    );
    let (program, found) = fang(&source);
    assert!(found.iter().all(|f| f.0.starts_with('W')), "{found:?}");
    let program = program.unwrap();
    let js = |name: &str| program.functions.iter().find(|f| f.name == name).unwrap().extern_js.clone().unwrap();
    let of = |module: &str, name: &str, new| hir::JsExtern { module: module.into(), name: name.into(), new };
    assert_eq!(js("chart"), of("chart.js", "Chart", true));
    assert_eq!(js("Chart.resize_to"), of("", "resizeTo", false));
    assert_eq!(js("Chart.iso"), of("", "toISOString", false));
    let params = |name: &str| program.functions.iter().find(|f| f.name == name).unwrap().params.len();
    assert_eq!((params("chart"), params("Chart.resize_to")), (1, 2));
    let chart = program.structs.iter().find(|s| s.name == "Chart").unwrap();
    assert_eq!(chart.extern_js, Some(of("chart.js", "Chart", false)));
    assert!(program.functions.iter().any(|f| f.name == "Chart.twice" && f.extern_js.is_none()));
}

#[test]
fn js_extern_errors() {
    const AT: &str = "@extern(module=\"m\", name=\"f\")\n";
    for text in [
        "@extern(module=\"m\")\ndef f()\n".to_string(),
        "@extern(module=\"m\", name=\"a b\")\ndef f()\n".to_string(),
        "@extern(module=\"m\", name=\"f\", new=1)\ndef f()\n".to_string(),
        "@extern(module=\"m\", name=\"f\", new=True)\ndef f() -> int\n".to_string(),
        format!("{AT}def f():\n    pass\n"),
        format!("{AT}def f[T](x: T)\n"),
        format!("{AT}def f(x: set[str])\n"),
        format!("{AT}def f(x: dict[int, str])\n"),
        format!("{AT}def f() -> Result[int, str]\n"),
        format!("{AT}def f(x: Channel[int])\n"),
        format!("{AT}struct S:\n    n: int\n"),
        format!("{AT}struct S[T]:\n    pass\n"),
        format!("{AT}@frozen\nstruct S:\n    pass\n"),
        format!("{AT}struct S:\n    def f(self):\n        pass\n"),
        format!("{AT}struct S:\n    def f()\n"),
        format!("{AT}struct S:\n    def f(self, x: Mutex[int])\n"),
        format!("{AT}struct S:\n    @extern(module=\"m\")\n    def f(self)\n"),
        "@extern(\"f\")\nstruct S:\n    pass\n".to_string(),
        format!("{AT}struct S:\n    pass\n\ndef make() -> S:\n    return S()\n"),
    ] {
        let (_, found) = fang(&format!("{text}{MAIN}"));
        let found: Vec<_> = found.into_iter().filter(|f| !f.0.starts_with('W')).collect();
        assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), [codes::BAD_JS_EXTERN], "{text}: {found:?}");
    }
}

#[test]
fn the_default_dialect_has_no_js_externs() {
    let text = "@extern(module=\"m\", name=\"f\")\n";
    assert_eq!(errors(&format!("{text}def f()\n{MAIN}")), [codes::BAD_ANNOTATION]);
    assert_eq!(errors(&format!("{text}struct S:\n    n: int\n{MAIN}")), [codes::BAD_ANNOTATION]);
    let mut sources = SourceMap::default();
    let text = format!("{text}struct S:\n    def f(self)\n{MAIN}");
    let file = sources.add("test.src", text.clone());
    let mut diags = Diagnostics::default();
    let tokens = lang_syntax::lex(file, &text, &mut diags);
    lang_syntax::parse(&tokens, &mut diags);
    assert_eq!(diags.sorted().iter().map(|d| d.code).collect::<Vec<_>>(), [codes::UNEXPECTED_TOKEN]);
}
