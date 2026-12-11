//! The CLI's textual grammar, pinned (SPEC-02 §12.16; BACKLOG SQ-55: the
//! grammar is code-owned by ONE module and golden-tested). Every case is the
//! whole output — a change to the grammar is a visible change here.

use latticedb_cli::args::Args;
use latticedb_cli::output::{Dual, Format, FormatError, Out, absent};
use latticedb_cli::syntax::{SyntaxError, split_line, split_script};
use serde_json::Value;

fn line(text: &str) -> Vec<String> {
    split_line(1, text).expect("tokenizes")
}

fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn owned(items: &[&str]) -> Vec<String> {
    words(items)
}

#[test]
fn words_flags_and_values() {
    assert_eq!(
        line(r#"create-node --graph pm --type task title="a b" amount=12"#),
        [
            "create-node",
            "--graph",
            "pm",
            "--type",
            "task",
            "title=a b",
            "amount=12"
        ]
    );
    assert_eq!(
        line("a\tb   c"),
        ["a", "b", "c"],
        "any whitespace separates"
    );
    assert_eq!(line("  lead"), ["lead"], "leading whitespace is nothing");
    assert_eq!(line("trail  "), ["trail"], "trailing whitespace is nothing");
    assert_eq!(line(""), Vec::<String>::new());
}

#[test]
fn quotes_and_escapes() {
    assert_eq!(line(r#""x y""#), ["x y"], "double quotes keep a space");
    assert_eq!(
        line(r"'lit \n'"),
        [r"lit \n"],
        "single quotes: nothing escapes"
    );
    assert_eq!(line(r#"a"b c"d"#), ["ab cd"], "quotes inside a word");
    assert_eq!(line(r#""""#), [""], "an empty quoted word is a word");
    assert_eq!(line("''"), [""]);
    assert_eq!(
        line(r#""\"\\ \n \t \r""#),
        ["\"\\ \n \t \r"],
        "the five escapes"
    );
    assert_eq!(
        line(r#""it's""#),
        ["it's"],
        "a single quote is plain in double quotes"
    );
    assert_eq!(
        line(r#"'say "hi"'"#),
        [r#"say "hi""#],
        "and the other way round"
    );
    assert_eq!(
        line("pre' mid'\"end \"post"),
        ["pre midend post"],
        "a word is its pieces joined"
    );
}

#[test]
fn comments_start_where_a_word_would() {
    assert_eq!(line("# whole line"), Vec::<String>::new());
    assert_eq!(line("cmd --x   # trailing"), ["cmd", "--x"]);
    assert_eq!(line("cmd #c"), ["cmd"]);
    assert_eq!(line("a#b"), ["a#b"], "`#` inside a word is the character");
    assert_eq!(
        line(r##"set-attr 7 title "# not a comment""##),
        ["set-attr", "7", "title", "# not a comment"],
        "nor inside quotes"
    );
    assert_eq!(line("cmd x#y"), ["cmd", "x#y"]);
    assert_eq!(
        line("cmd 'a'#b"),
        ["cmd", "a#b"],
        "after a closing quote it is the word's"
    );
}

#[test]
fn a_broken_line_names_its_place() {
    assert_eq!(
        split_line(7, r#"set-attr 7 title "never closed"#),
        Err(SyntaxError::UnterminatedQuote {
            line: 7,
            column: 18,
            quote: '"'
        })
    );
    assert_eq!(
        split_line(2, "set-attr 7 title 'x"),
        Err(SyntaxError::UnterminatedQuote {
            line: 2,
            column: 18,
            quote: '\''
        })
    );
    assert_eq!(
        split_line(3, r#"cmd "bad \q escape""#),
        Err(SyntaxError::UnknownEscape {
            line: 3,
            column: 10,
            escape: 'q'
        })
    );
    assert_eq!(
        split_line(4, r#"cmd "dangling \"#),
        Err(SyntaxError::UnterminatedQuote {
            line: 4,
            column: 5,
            quote: '"'
        }),
        "an escaped quote does not close, and the line ends open"
    );
    assert_eq!(
        split_line(1, "a 'b").unwrap_err().to_string(),
        "line 1, column 3: ' is never closed"
    );
    assert_eq!(
        split_line(1, r#""\z""#).unwrap_err().to_string(),
        r#"line 1, column 2: unknown escape \z (defined: \" \\ \n \t \r)"#
    );
}

#[test]
fn a_script_keeps_line_numbers_and_skips_nothing_else() {
    let script = "\n# comment\ncreate-node --graph pm\n\n  \nset-attr 7 title x\n";
    assert_eq!(
        split_script(script).expect("tokenizes"),
        [
            (3, owned(&["create-node", "--graph", "pm"])),
            (6, owned(&["set-attr", "7", "title", "x"])),
        ]
    );
    let broken = "ok one\nok two\nbad 'quote\n";
    assert_eq!(
        split_script(broken),
        Err(SyntaxError::UnterminatedQuote {
            line: 3,
            column: 5,
            quote: '\''
        }),
        "the error names the line"
    );
    assert_eq!(split_script(""), Ok(Vec::new()));
}

#[test]
fn flags_parse_against_the_verb() {
    const VALUES: [&str; 3] = ["graph", "type", "parent"];
    const SWITCHES: [&str; 1] = ["cascade"];

    let a = Args::parse(
        &words(&["7", "--graph", "pm", "--cascade"]),
        &VALUES,
        &SWITCHES,
    )
    .expect("parses");
    assert_eq!(a.flag("graph"), Some("pm"));
    assert!(a.has("cascade"));
    assert_eq!(a.flag("parent"), None, "an absent flag reads as absent");
    assert!(!a.has("type"));
    assert_eq!(a.positional(), ["7"]);

    let a =
        Args::parse(&words(&["--graph=pm", "--type=task"]), &VALUES, &SWITCHES).expect("parses");
    assert_eq!(
        (a.flag("graph"), a.flag("type")),
        (Some("pm"), Some("task"))
    );

    let a = Args::parse(
        &words(&["--", "--graph", "is a positional"]),
        &VALUES,
        &SWITCHES,
    )
    .expect("parses");
    assert_eq!(
        a.positional(),
        ["--graph", "is a positional"],
        "`--` ends the flags"
    );

    let a = Args::parse(&words(&["-", "--graph", "-1"]), &VALUES, &SWITCHES).expect("parses");
    assert_eq!(a.flag("graph"), Some("-1"), "a single dash is not a flag");
    assert_eq!(a.positional(), ["-"]);

    let a = Args::parse(
        &words(&["x", "--type", "task", "y", "--parent", "3", "z"]),
        &VALUES,
        &SWITCHES,
    )
    .expect("parses");
    assert_eq!(
        a.positional(),
        ["x", "y", "z"],
        "flags and positionals interleave; positionals keep their order"
    );
}

#[test]
fn flags_the_verb_does_not_define_are_errors_that_name_them() {
    const VALUES: [&str; 2] = ["graph", "k-min"];
    const SWITCHES: [&str; 1] = ["cascade"];
    let parse =
        |items: &[&str]| Args::parse(&words(items), &VALUES, &SWITCHES).map_err(|e| e.to_string());
    assert_eq!(
        parse(&["--orde", "asc"]).unwrap_err(),
        "unknown flag `--orde`; this command takes: --graph <v>, --k-min <v>, --cascade"
    );
    assert_eq!(
        parse(&["--graph", "--cascade"]).unwrap_err(),
        "flag `--graph` needs a value, not `--cascade`",
        "a switch where a value belongs is never taken as the value"
    );
    assert_eq!(
        parse(&["--graph"]).unwrap_err(),
        "flag `--graph` needs a value"
    );
    assert_eq!(
        parse(&["--cascade=yes"]).unwrap_err(),
        "flag `--cascade` takes no value"
    );
    assert_eq!(
        parse(&["--graph", "a", "--graph", "b"]).unwrap_err(),
        "flag `--graph` is given twice"
    );
    assert_eq!(
        Args::parse(&["--x".to_string()], &[], &[])
            .unwrap_err()
            .to_string(),
        "unknown flag `--x`; this command takes: no flags"
    );
}

#[test]
fn positionals_are_counted() {
    let none = Args::parse(&[], &[], &[]).expect("parses");
    assert_eq!(
        none.one_positional("node id").unwrap_err().to_string(),
        "missing node id"
    );
    assert!(none.no_positionals().is_ok());
    let many = Args::parse(&words(&["a", "b"]), &[], &[]).expect("parses");
    assert_eq!(
        many.one_positional("node id").unwrap_err().to_string(),
        "expected one node id, got 2"
    );
    assert_eq!(
        many.no_positionals().unwrap_err().to_string(),
        "unexpected argument `a`"
    );
    assert_eq!(
        Args::parse(&words(&["one"]), &[], &[])
            .expect("parses")
            .one_positional("x"),
        Ok("one")
    );
}

#[test]
fn output_is_aligned_text_or_json_lines_with_the_same_fields() {
    let mut text = Out::new(Format::Text);
    text.record(&[("key", Value::from("ops")), ("database_id", Value::from(2))]);
    assert_eq!(text.finish(), "key          ops\ndatabase_id  2\n");

    let mut json = Out::new(Format::Json);
    json.record(&[
        ("key", Value::from("ops")),
        ("database_id", Value::from(2)),
        ("present", Value::from(true)),
    ]);
    assert_eq!(
        json.finish(),
        "{\"database_id\":2,\"key\":\"ops\",\"present\":true}\n"
    );

    let row = |a: &str, b: u64, c: bool| -> Vec<Dual> {
        vec![
            Value::from(a).into(),
            Value::from(b).into(),
            Value::from(c).into(),
        ]
    };
    let rows = [row("pm", 1, true), row("operations", 20, false)];
    let mut text = Out::new(Format::Text);
    text.table(&["key", "database_id", "present"], &rows);
    assert_eq!(
        text.finish(),
        "key         database_id  present\npm          1            true\noperations  20           false\n"
    );

    let mut json = Out::new(Format::Json);
    json.table(&["key", "database_id", "present"], &rows);
    assert_eq!(
        json.finish(),
        "{\"database_id\":1,\"key\":\"pm\",\"present\":true}\n\
         {\"database_id\":20,\"key\":\"operations\",\"present\":false}\n"
    );

    let mut empty = Out::new(Format::Text);
    empty.table(&["key"], &[]);
    assert_eq!(
        empty.finish(),
        "",
        "an empty table prints nothing, not a header"
    );

    let mut note = Out::new(Format::Text);
    note.note("for humans");
    assert_eq!(note.finish(), "for humans\n");
    let mut note = Out::new(Format::Json);
    note.note("for humans");
    assert_eq!(note.finish(), "", "a machine consumer gets no prose");

    // A cell's two faces: the literal for humans, the value for machines.
    let faces = [vec![Dual(Value::from(7), "seven".into()), absent()]];
    let mut text = Out::new(Format::Text);
    text.table(&["n", "cell"], &faces);
    assert_eq!(
        text.finish(),
        "n      cell\nseven  \n",
        "an absent cell is empty in text"
    );
    let mut json = Out::new(Format::Json);
    json.table(&["n", "cell"], &faces);
    assert_eq!(json.finish(), "{\"cell\":null,\"n\":7}\n");
    assert!(Out::new(Format::Json).is_json() && !Out::new(Format::Text).is_json());
    assert_eq!(Format::parse("text"), Some(Format::Text));
    assert_eq!(Format::parse("text"), Some(Format::Text));
    assert_eq!(Format::parse("json"), Some(Format::Json));
    assert_eq!(Format::parse("yaml"), None);
    assert_eq!(
        FormatError("yaml".into()).to_string(),
        "unknown format `yaml`; --format takes text or json"
    );
}

#[test]
fn a_repeatable_flag_collects_every_value() {
    let a = Args::parse_with(
        &words(&["--where", "a=1..2", "--where", "b=3..4", "--kind", "guard"]),
        &["where", "kind"],
        &[],
        &["where"],
    )
    .expect("parses");
    assert_eq!(a.all("where"), ["a=1..2", "b=3..4"]);
    assert_eq!(
        a.flag("where"),
        Some("a=1..2"),
        "the first, for a single read"
    );
    assert!(a.has("where"));
    assert_eq!(a.all("kind"), ["guard"]);
    assert!(a.all("nope").is_empty());
    assert_eq!(
        Args::parse_with(
            &words(&["--kind", "a", "--kind", "b"]),
            &["kind"],
            &[],
            &["where"]
        )
        .unwrap_err()
        .to_string(),
        "flag `--kind` is given twice",
        "only a declared repeatable repeats"
    );
}

#[test]
fn out_flush_to_writes_clears_and_flushes_the_sink() {
    struct CountingSink {
        bytes: Vec<u8>,
        flushes: usize,
    }
    impl std::io::Write for CountingSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    let mut sink = CountingSink {
        bytes: Vec::new(),
        flushes: 0,
    };
    let mut out = Out::new(Format::Json);
    out.flush_to(&mut sink).expect("empty flush");
    assert_eq!(sink.flushes, 0, "empty Out does not touch sink");

    out.record(&[("k", Value::from(1))]);
    out.flush_to(&mut sink).expect("first flush");
    assert_eq!(sink.flushes, 1);
    assert_eq!(
        String::from_utf8(sink.bytes.clone()).unwrap(),
        "{\"k\":1}\n"
    );

    // Buffer was cleared: second flush writes nothing and does not duplicate.
    out.flush_to(&mut sink).expect("second flush");
    assert_eq!(sink.flushes, 1);
    assert_eq!(out.finish(), "");
}
