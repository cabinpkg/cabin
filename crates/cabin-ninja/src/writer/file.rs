//! What Ninja reads of a whole `build.ninja`.

use super::rules::read_rule;
use super::table::{
    all_accepted, distinct, every, lists, read_rules, rules, section, table, values,
};
use super::*;
use crate::escape::pipe_name;
use crate::lexer_model::*;
use crate::manifest_model::{
    Statement, assign, eval_paths, read_default, read_header, read_statement, read_statements,
};
use crate::statement::{
    default_text, expanded_defaults, pieces, reads_as_statements, statements_of,
};

verus! {

type Env = spec_fn(Seq<char>) -> Seq<char>;
type Rule = (Seq<char>, Seq<(Seq<char>, Seq<Unit>)>);

/// A statement behind the header.
pub(super) ghost enum Item {
    Rule(Rule),
    Edge(Statement),
    Defaults(Seq<Seq<Unit>>),
}

/// Every rule, then every edge, then the default targets if there are
/// any.
pub(super) open spec fn in_order(rules: Seq<Rule>, edges: Seq<Statement>, defaults: Seq<Seq<Unit>>) -> Seq<Item> {
    rules.map_values(|r: Rule| Item::Rule(r)) + edges.map_values(|e: Statement| Item::Edge(e))
        + if defaults.len() == 0 { seq![] } else { seq![Item::Defaults(defaults)] }
}

pub(super) open spec fn starts(input: Seq<char>, word: Seq<char>) -> bool {
    input.len() >= word.len() && input.take(word.len() as int) == word
}

/// The loop of `ManifestParser::Parse` behind the header (Ninja 1.10.0
/// and 1.13.2, src/manifest_parser.cc): the next word decides which
/// statement is read, up to the end of the file. The statements come in
/// the order read. `None` where a line is none of those Cabin writes or
/// does not read as one, and when `turns` turns of the loop do not reach
/// the end.
///
/// This is the syntax. Ninja also refuses a statement that does not fit
/// those before it: a rule it has or cannot take, an edge whose rule it
/// does not have yet, an output listed twice, a `dyndep` that is no input
/// of its edge, or a default target that no edge names.
pub(super) open spec fn read_body(input: Seq<char>, turns: nat) -> Option<Seq<Item>>
    decreases turns,
{
    if input.len() == 0 {
        Some(seq![])
    } else if turns == 0 {
        None
    } else if input[0] == '\n' {
        read_body(input.skip(1), (turns - 1) as nat)
    } else if starts(input, "rule "@) {
        match read_rule(input) {
            Some((rule, rest)) => then(Item::Rule(rule), read_body(rest, (turns - 1) as nat)),
            None => None,
        }
    } else if starts(input, "build "@) {
        match read_statement(input.skip(6)) {
            Some((edge, n)) => then(Item::Edge(edge), read_body(input.skip(6 + n as int), (turns - 1) as nat)),
            None => None,
        }
    } else if starts(input, "default "@) {
        match read_default(input.skip(8)) {
            Some((targets, n)) => then(Item::Defaults(targets), read_body(input.skip(8 + n as int), (turns - 1) as nat)),
            None => None,
        }
    } else {
        None
    }
}

pub(super) open spec fn then(item: Item, more: Option<Seq<Item>>) -> Option<Seq<Item>> {
    match more {
        Some(items) => Some(seq![item] + items),
        None => None,
    }
}

/// The version a file asks for, its variables, and its statements.
pub(super) open spec fn read_file(text: Seq<char>, outer: Env, turns: nat) -> Option<(Seq<char>, Env, Seq<Item>)> {
    match read_header(text, outer) {
        Some((version, env, n)) => match read_body(text.skip(n as int), turns) {
            Some(items) => Some((version, env, items)),
            None => None,
        },
        None => None,
    }
}

proof fn lemma_one_rule(input: Seq<char>, rule: Rule, rest: Seq<char>, items: Seq<Item>, turns: nat)
    requires
        read_rule(input) == Some((rule, rest)),
        read_body(rest, turns) == Some(items),
    ensures
        read_body(input, turns + 1) == Some(seq![Item::Rule(rule)] + items),
{
    reveal_strlit("rule ");
    assert(input.take(5)[0] == 'r');
    assert(input[0] == 'r');
}

proof fn lemma_rules(input: Seq<char>, count: nat, rules: Seq<Rule>, rest: Seq<char>, items: Seq<Item>, turns: nat)
    requires
        read_rules(input, count) == Some((rules, rest)),
        read_body(rest, turns) == Some(items),
    ensures
        read_body(input, turns + count) == Some(rules.map_values(|r: Rule| Item::Rule(r)) + items),
    decreases count,
{
    hide(read_rule);
    hide(read_body);
    let f = |r: Rule| Item::Rule(r);
    if count == 0 {
        assert(rules.map_values(f) + items =~= items);
    } else {
        let (rule, after) = read_rule(input).unwrap();
        let (more, _) = read_rules(after, (count - 1) as nat).unwrap();
        lemma_rules(after, (count - 1) as nat, more, rest, items, turns);
        lemma_one_rule(input, rule, after, more.map_values(f) + items, (turns + count - 1) as nat);
        assert(rules.map_values(f) + items =~= seq![Item::Rule(rule)] + (more.map_values(f) + items));
    }
}

/// An edge takes two turns, one for its blank line.
proof fn lemma_one_edge(input: Seq<char>, edge: Statement, n: nat, items: Seq<Item>, turns: nat)
    requires
        input.len() >= 6, input.take(6) == "build "@,
        read_statement(input.skip(6)) == Some((edge, n)),
        6 + n < input.len(), input[6 + n as int] == '\n',
        read_body(input.skip(7 + n as int), turns) == Some(items),
    ensures
        read_body(input, turns + 2) == Some(seq![Item::Edge(edge)] + items),
{
    hide(read_statement);
    reveal_strlit("rule ");
    reveal_strlit("build ");
    assert(input.take(6)[0] == 'b');
    assert(input[0] == 'b');
    assert(!starts(input, "rule "@)) by {
        if starts(input, "rule "@) { assert(input.take(5)[0] == 'r'); }
    }
    let blank = input.skip(6 + n as int);
    assert(blank[0] == '\n' && blank.skip(1) =~= input.skip(7 + n as int));
    assert(read_body(blank, turns + 1) == Some(items));
}

proof fn lemma_edges(input: Seq<char>, count: nat, edges: Seq<Statement>, rest: Seq<char>, items: Seq<Item>, turns: nat)
    requires
        read_statements(input, count) == Some((edges, rest)),
        read_body(rest, turns) == Some(items),
    ensures
        read_body(input, turns + 2 * count) == Some(edges.map_values(|e: Statement| Item::Edge(e)) + items),
    decreases count,
{
    hide(read_statement);
    hide(read_body);
    let f = |e: Statement| Item::Edge(e);
    if count == 0 {
        assert(edges.map_values(f) + items =~= items);
    } else {
        let (prev, mid) = read_statements(input, (count - 1) as nat).unwrap();
        let (edge, n) = read_statement(mid.skip(6)).unwrap();
        lemma_one_edge(mid, edge, n, items, turns);
        lemma_edges(input, (count - 1) as nat, prev, mid, seq![Item::Edge(edge)] + items, turns + 2);
        assert(turns + 2 + 2 * (count - 1) == turns + 2 * count);
        assert(edges.map_values(f) + items =~= prev.map_values(f) + (seq![Item::Edge(edge)] + items));
    }
}

proof fn lemma_defaults(paths: Seq<Seq<char>>, turns: nat)
    requires paths.len() > 0 ==> expanded_defaults(paths), turns > 0,
    ensures
        read_body(default_text(paths), turns) == Some(in_order(seq![], seq![], pieces(paths))),
{
    hide(read_default);
    let text = default_text(paths);
    if paths.len() == 0 {
        assert(in_order(seq![], seq![], pieces(paths)) =~= seq![]);
    } else {
        reveal_strlit("rule ");
        reveal_strlit("build ");
        reveal_strlit("default ");
        reveal_strlit("default");
        assert(text.len() >= 8);
        assert(text.take(8)[0] == 'd');
        assert(text[0] == 'd');
        assert(!starts(text, "rule "@)) by { if starts(text, "rule "@) { assert(text.take(5)[0] == 'r'); } }
        assert(!starts(text, "build "@)) by { if starts(text, "build "@) { assert(text.take(6)[0] == 'b'); } }
        let behind = text.skip(8);
        assert(behind + Seq::<char>::empty() =~= behind);
        assert(read_default(behind) == Some((pieces(paths), behind.len())));
        assert(starts(text, "default "@));
        assert(text.skip(8 + behind.len() as int) =~= Seq::<char>::empty());
        assert(text.skip(8 + behind.len() as int).len() == 0);
        assert(read_body(text.skip(8 + behind.len() as int), (turns - 1) as nat) == Some(Seq::<Item>::empty()));
        assert(in_order(seq![], seq![], pieces(paths)) =~= seq![Item::Defaults(pieces(paths))] + Seq::<Item>::empty());
    }
}

/// The variables of the file, over those in force before it.
pub(super) open spec fn variables(outer: Env, version: Seq<char>) -> Env {
    assign(assign(outer, "ninja_required_version"@, version), pipe_name(), seq!['|'])
}

/// Theorem: the header and rules, then the statements, then the defaults
/// read as just those.
pub(super) proof fn lemma_file(
    start: Seq<char>, body: Seq<char>, dialect: Dialect, assembles: bool, modules: bool, by_line: bool, runner: Seq<char>,
    edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>, paths: Seq<Seq<char>>, outer: Env, turns: nat,
)
    requires
        section(start, dialect, assembles, modules, by_line, runner),
        reads_as_statements(body, edges, bindings),
        paths.len() > 0 ==> expanded_defaults(paths),
        turns > every(dialect, assembles, modules, by_line, runner).len() + 2 * edges.len(),
    ensures ({
        let version = if modules { "1.11"@ } else { "1.10"@ };
        let env = variables(outer, version);
        &&& read_file(start + body + default_text(paths), outer, turns) == Some((version, env, in_order(
            table(every(dialect, assembles, modules, by_line, runner)), statements_of(edges, bindings), pieces(paths),
        )))
        &&& eval_paths(pieces(paths), env) == paths
    }),
{
    hide(read_rule);
    hide(read_rules);
    hide(read_body);
    hide(read_header);
    hide(read_statements);
    hide(rules);
    hide(distinct);
    hide(all_accepted);
    let all = every(dialect, assembles, modules, by_line, runner);
    let rest = rules(dialect, assembles, modules, by_line, runner);
    let version = if modules { "1.11"@ } else { "1.10"@ };
    let (head, mode, more) = choose|head: Seq<char>, mode: NinjaDeps, more: Seq<char>| {
        &&& start == head + more
        &&& (mode is Gcc) == (dialect is GnuLike)
        &&& super::rules::supported(mode) && #[trigger] super::rules::preamble(head, modules, mode)
        &&& #[trigger] lists(more, rest)
        &&& values(all[0].lines) == super::rules::bindings(mode)
        &&& values(all[1].lines) == super::rules::bindings(mode)
    };
    let tail = default_text(paths);
    let below = body + tail;
    let text = start + body + tail;
    let edged = statements_of(edges, bindings);
    let last = in_order(seq![], seq![], pieces(paths));
    let spare = (turns - all.len() - 2 * edges.len()) as nat;
    lemma_defaults(paths, spare);
    assert(read_statements(body + tail, edges.len()) == Some((edged, tail)));
    lemma_edges(below, edges.len(), edged, tail, last, spare);
    let read = edged.map_values(|e: Statement| Item::Edge(e)) + last;
    assert(read_rules(more + below, rest.len()) == Some((table(rest), below)));
    lemma_rules(more + below, rest.len(), table(rest), below, read, spare + 2 * edges.len());
    let read = table(rest).map_values(|r: Rule| Item::Rule(r)) + read;
    assert(text =~= head + (more + below));
    let (c, cxx) = (("c_compile"@, super::rules::bindings(mode)), ("cxx_compile"@, super::rules::bindings(mode)));
    assert(super::rules::read_preamble(head + (more + below), outer) == Some((version, variables(outer, version), c, cxx, more + below)));
    let (_, _, n) = read_header(text, outer).unwrap();
    let (_, after) = read_rule(text.skip(n as int)).unwrap();
    lemma_one_rule(after, cxx, more + below, read, (turns - 2) as nat);
    lemma_one_rule(text.skip(n as int), c, after, seq![Item::Rule(cxx)] + read, (turns - 1) as nat);
    assert(table(all) =~= seq![c] + (seq![cxx] + table(rest)));
    assert(in_order(table(all), edged, pieces(paths)) =~= seq![Item::Rule(c)] + (seq![Item::Rule(cxx)] + read));
    let env = variables(outer, version);
    assert(env(pipe_name()) == seq!['|']);
    if paths.len() == 0 {
        assert(eval_paths(pieces(paths), env) =~= paths);
    }
}

} // verus!
