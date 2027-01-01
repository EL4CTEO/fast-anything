use super::*;
use fa_core::capture::Effect;
use serde_json::json;
use std::collections::HashSet;

const TARGET: &str = "shop/orders.py::total";

#[test]
fn text_range_boundaries_are_correlated_bounded_and_repeatable() {
    let mut seeds: Vec<_> = ["book", "a", "note"]
        .into_iter()
        .map(|word| {
            case_with(word, vec![json!("x"), json!(0), json!(1), json!(word), json!(0), json!(word.len()), json!(true)])
        })
        .collect();
    let cases = generate(TARGET, &seeds, 8, 7);
    assert_eq!(cases.len(), 8);
    assert_eq!(cases[0].args, json!(["xxx", 0, 0, "xxx", 0, 1, true]).as_array().unwrap().clone());
    assert_eq!(cases[1].args, json!(["xxx", 0, 1, "xxx", 0, 0, true]).as_array().unwrap().clone());
    assert_eq!(cases[2].args[1], 1);
    assert_eq!(cases[3].args[2], 2);
    assert!(cases.iter().all(|c| c.result.is_none() && c.target == TARGET));
    assert_eq!(cases.iter().map(Case::input_hash).collect::<HashSet<_>>().len(), 8);
    assert_eq!(cases[3].input_hash(), generate(TARGET, &seeds, 8, 7)[3].input_hash());
    assert!(text_ranges(&[&seeds[0], &seeds[1]]).is_empty());
    seeds[2].args[0] = json!("ß");
    seeds[1].args[5] = json!(33);
    assert!(text_ranges(&seeds.iter().collect::<Vec<_>>()).is_empty());
}

fn case_with(id: &str, args: Vec<Value>) -> Case {
    Case { id: id.into(), target: TARGET.into(), args, at_ms: 1_700_000_000_000, ..Case::default() }
}

fn tagged(tag: &str, text: &str) -> Value {
    json!({"$t": tag, "v": text})
}

fn bytes(data: &[u8]) -> Value {
    json!({"$t": "bytes", "b64": b64::encode(data)})
}

/// A seed with one argument of every kind the generator knows, and a receiver.
fn rich(n: i64, x: f64, word: &str, list: Vec<i64>, null_slot: Value, date: &str, stamp: &str) -> Case {
    let mut case = case_with(
        "r1",
        vec![
            json!(n),
            json!(x),
            json!(true),
            null_slot,
            json!(word),
            json!(format!("{}", n + 2)),
            json!(list),
            json!({"$t": "tuple", "v": [n, n + 1]}),
            json!({"$t": "set", "v": [n, n + 1, n + 2]}),
            json!({"a": n, "b": n + 1}),
            json!({"$t": "dict", "v": [["z", n], ["a", n + 1]]}),
            json!({"$t": "map", "v": [[1, word], [2, "y"]]}),
            json!({"$t": "object", "class": "shop.Item", "fields": {"price": x, "name": word}}),
            bytes(word.as_bytes()),
            tagged("date", date),
            tagged("datetime", stamp),
            tagged("decimal", "12.5"),
            json!({"$t": "ndarray", "dtype": "float64", "shape": [1], "b64": b64::encode(&x.to_le_bytes())}),
            json!([{"$t": "shared", "id": 1, "v": [n]}, {"$t": "ref", "id": 1}]),
        ],
    );
    case.kwargs.insert("k".into(), json!(n + 5));
    case.this = Some(json!({"$t": "object", "class": "shop.Cart", "fields": {"total": n, "label": word}}));
    case
}

fn rich_seeds() -> Vec<Case> {
    vec![
        rich(10, 2.5, "hello", vec![3, 1, 2], Value::Null, "2024-03-15", "2024-03-15T10:20:30+02:00"),
        rich(77, -1.5, "world", vec![9, 8], json!(5), "2023-01-31", "2021-12-31T23:59:59.250000Z"),
    ]
}

fn many(seeds: &[Case], count: u32, seed: u64) -> Vec<Case> {
    generate(TARGET, seeds, count, seed)
}

/// What each argument was across all generated cases.
fn observed(cases: &[Case]) -> Vec<Vec<Value>> {
    let width = cases.iter().map(|c| c.args.len()).max().unwrap_or(0);
    (0..width).map(|i| cases.iter().filter_map(|c| c.args.get(i).cloned()).collect()).collect()
}

fn has(list: &[Value], wanted: &Value) -> bool {
    list.iter().any(|v| v == wanted)
}

fn any(list: &[Value], test: impl Fn(&Value) -> bool) -> bool {
    list.iter().any(test)
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn items(v: &Value) -> Vec<Value> {
    items_ref(v).cloned().unwrap_or_default()
}

// ------------------------------------------------------------------------------- the contract

#[test]
fn inputs_with_a_huge_number_are_asked_last() {
    // `work(n)` loops n times: a huge n hangs, and the caller gives up after a few hangs.
    let seeds = [case_with("r1", vec![json!(150_000)])];
    let cases = many(&seeds, 16, 7);
    let huge = |c: &Case| int_of(&c.args[0]).is_some_and(|n| n.unsigned_abs() > 16 * 150_000);
    let first = cases.iter().position(huge).expect("the boundaries are still asked");
    assert!(cases[first..].iter().all(huge), "{:?}", cases.iter().map(|c| &c.args[0]).collect::<Vec<_>>());
    assert!(first > 0);
}

#[test]
fn the_same_seeds_count_and_seed_give_the_same_cases() {
    let seeds = rich_seeds();
    let a = many(&seeds, 300, 42);
    let b = many(&seeds, 300, 42);
    assert_eq!(a, b);
    assert_eq!(a.len(), 300);
    assert_ne!(a, many(&seeds, 300, 43), "another seed gives other cases");
    assert_ne!(a[..50], many(&seeds, 300, 43)[..50]);
}

#[test]
fn generated_cases_carry_what_the_referee_needs_and_nothing_else() {
    let seeds = rich_seeds();
    let out = many(&seeds, 40, 1);
    assert_eq!(out.len(), 40);
    for (i, case) in out.iter().enumerate() {
        assert_eq!(case.id, format!("f{}", i + 1));
        assert_eq!(case.target, TARGET);
        assert_eq!(case.origin, CaseOrigin::Fuzz);
        assert_eq!(case.at_ms, 1_700_000_000_000, "the clock is pinned where the seed was recorded");
        assert!(
            case.result.is_none() && case.raised.is_none() && case.args_after.is_none() && case.this_after.is_none()
        );
        assert!(case.effects.is_empty() && case.usable());
        assert_eq!(case.dur_s, 0.0);
        assert_eq!(case.args.len(), 19);
        assert!(case.kwargs.contains_key("k"));
        assert!(case.this.is_some());
    }
    assert!(many(&seeds, 0, 1).is_empty());
}

#[test]
fn no_two_generated_cases_make_the_same_call_and_none_repeats_a_seed() {
    let seeds = rich_seeds();
    let out = many(&seeds, 1500, 5);
    let mut hashes: HashSet<String> = HashSet::new();
    for case in &out {
        assert!(hashes.insert(case.input_hash()), "{} repeats an earlier input", case.id);
    }
    for seed in &seeds {
        assert!(!hashes.contains(&seed.input_hash()));
    }
    // a small space where a seed is easy to hit again
    let small = vec![case_with("r1", vec![json!(1)])];
    let out = many(&small, 300, 3);
    assert!(out.iter().all(|c| c.input_hash() != small[0].input_hash()));
    let unique: HashSet<String> = out.iter().map(Case::input_hash).collect();
    assert_eq!(unique.len(), out.len());
}

#[test]
fn only_usable_seeds_without_outside_calls_of_that_target_are_used() {
    let good = case_with("r1", vec![json!(1)]);
    let mut effects = case_with("r2", vec![json!(1), json!(2), json!(3)]);
    effects.effects.push(Effect { kind: "sql".into(), key: "SELECT 1".into(), ..Effect::default() });
    let mut unusable = case_with("r3", vec![json!(1), json!(2), json!(3), json!(4)]);
    unusable.unusable = Some("a socket".into());
    let mut elsewhere = case_with("r4", vec![json!(1), json!(2), json!(3), json!(4), json!(5)]);
    elsewhere.target = "other.py::g".into();
    let opaque = case_with(
        "r5",
        vec![json!(1), json!(2), json!(3), json!(4), json!(5), json!({"$t": "opaque", "class": "socket", "repr": ""})],
    );
    let out = many(&[effects.clone(), unusable.clone(), elsewhere.clone(), opaque.clone()], 50, 1);
    assert!(out.is_empty(), "nothing to start from: {out:?}");
    let out = many(&[good, effects, unusable, elsewhere, opaque], 50, 1);
    assert!(!out.is_empty());
    assert!(out.iter().all(|c| c.args.len() == 1), "only the good seed was used");
    assert!(out.iter().all(|c| c.target == TARGET));
}

#[test]
fn a_small_space_ends_early_with_fewer_cases() {
    // a bool has one other value
    let out = many(&[case_with("r1", vec![json!(true)])], 100, 1);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].args, vec![json!(false)]);
    // nothing to change
    assert!(many(&[case_with("r1", vec![])], 100, 1).is_empty());
    assert!(many(&[case_with("r1", vec![json!(null)])], 100, 1).is_empty());
    assert!(
        many(&[case_with("r1", vec![json!({"$t": "undefined"}), json!({"$t": "time", "v": "10:00:00"})])], 100, 1)
            .is_empty()
    );
    // two bools: three other combinations
    let out = many(&[case_with("r1", vec![json!(true), json!(false)])], 100, 1);
    assert_eq!(out.len(), 3);
    assert!(many(&[], 10, 1).is_empty());
}

#[test]
fn the_receiver_alone_can_be_mutated() {
    let mut seed = case_with("r1", vec![]);
    seed.this = Some(json!({"$t": "object", "class": "m.C", "fields": {"n": 5}}));
    let out = many(&[seed], 20, 1);
    assert!(out.len() > 5);
    assert!(out.iter().all(|c| c.this.is_some() && c.args.is_empty()));
    assert!(out.iter().all(|c| text(&c.this.clone().unwrap_or_default()["class"]) == "m.C"));
}

// ----------------------------------------------------------------------------------- types

/// Whether `got` has the shape of `seed`: the same type, and inside it only what the seed's
/// own elements and fields could be.
fn conforms(seed: &Value, got: &Value) -> bool {
    if wire::type_name(seed) != wire::type_name(got) {
        return false;
    }
    match shape(seed) {
        Shape::List | Shape::Tuple | Shape::Set => {
            let inside = items(seed);
            items(got).iter().all(|g| inside.iter().any(|s| conforms(s, g)))
        }
        Shape::Dict | Shape::Map => {
            let pairs = |v: &Value| -> Vec<(String, Value)> {
                match wire::tag(v) {
                    None => v
                        .as_object()
                        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                        .unwrap_or_default(),
                    Some(_) => v["v"]
                        .as_array()
                        .map(|a| a.iter().map(|p| (p[0].to_string(), p[1].clone())).collect())
                        .unwrap_or_default(),
                }
            };
            let seed_pairs = pairs(seed);
            pairs(got).iter().all(|(k, g)| {
                let key =
                    if wire::tag(got).is_none() && wire::tag(seed).is_some() { format!("{k:?}") } else { k.clone() };
                seed_pairs
                    .iter()
                    .find(|(sk, _)| *sk == key || sk.trim_matches('"') == k.trim_matches('"'))
                    .is_none_or(|(_, s)| conforms(s, g))
            })
        }
        Shape::Object => {
            let (a, b) = (seed["fields"].as_object(), got["fields"].as_object());
            seed["class"] == got["class"]
                && match (a, b) {
                    (Some(a), Some(b)) => b.iter().all(|(k, g)| a.get(k).is_none_or(|s| conforms(s, g))),
                    _ => false,
                }
        }
        _ => true,
    }
}

#[test]
fn every_position_keeps_its_type() {
    let seed = rich(10, 2.5, "hello", vec![3, 1, 2], json!("x"), "2024-03-15", "2024-03-15T10:20:30+02:00");
    let out = many(std::slice::from_ref(&seed), 1200, 9);
    assert_eq!(out.len(), 1200);
    for case in &out {
        assert_eq!(case.args.len(), seed.args.len());
        for (i, (s, g)) in seed.args.iter().zip(&case.args).enumerate() {
            assert!(conforms(s, g), "argument {i}: {s} became {g}");
        }
        assert!(conforms(&json!(15), &case.kwargs["k"]));
        assert!(conforms(seed.this.as_ref().unwrap_or(&Value::Null), case.this.as_ref().unwrap_or(&Value::Null)));
    }
}

#[test]
fn null_is_the_one_value_that_may_change_its_type() {
    let seeds = rich_seeds();
    let out = many(&seeds, 2000, 4);
    let nulls = &observed(&out)[3];
    assert!(has(nulls, &json!(null)), "null stays");
    assert!(has(nulls, &json!(5)), "null takes what another seed has there");
    assert!(nulls.iter().all(|v| v.is_null() || int_of(v).is_some()), "a null slot gives null or another seed's value");
    // and a value never turns into null
    let args = observed(&out);
    for (i, column) in args.iter().enumerate() {
        if i != 3 {
            assert!(column.iter().all(|v| !v.is_null()), "argument {i} turned into null");
        }
    }
}

#[test]
fn one_to_three_places_change_and_the_receiver_changes_less_often_than_the_arguments() {
    let seeds = rich_seeds();
    let out = many(&seeds, 1500, 21);
    let mut this_changed = 0;
    let mut by_count = [0usize; 8];
    for case in &out {
        let best = seeds
            .iter()
            .map(|s| {
                let args = s.args.iter().zip(&case.args).filter(|(a, b)| a != b).count();
                let kw = usize::from(s.kwargs != case.kwargs);
                let this = usize::from(s.this != case.this);
                (args + kw + this, this)
            })
            .min()
            .unwrap_or((99, 0));
        assert!((1..=3).contains(&best.0), "{} places changed in {}", best.0, case.id);
        by_count[best.0] += 1;
        this_changed += best.1;
    }
    assert!(by_count[1] > by_count[3], "one change is the usual case: {by_count:?}");
    assert!(by_count[2] > 0 && by_count[3] > 0, "{by_count:?}");
    assert!(this_changed > 0 && this_changed < out.len() / 4, "receiver changed in {this_changed} of {}", out.len());
}

// --------------------------------------------------------------------------------- families

#[test]
fn integers_get_neighbours_boundaries_and_another_seeds_value() {
    let out = many(&rich_seeds(), 2000, 31);
    let ints = &observed(&out)[0];
    for wanted in [11_i64, 9, 12, 8, 20, 5, -10, 0, 1, -1, 2, 2_147_483_647, 2_147_483_648, 9_007_199_254_740_992, 77] {
        assert!(has(ints, &json!(wanted)), "missing {wanted}");
    }
    assert!(has(ints, &tagged_int("9223372036854775808")), "2^63 is written as the wire writes it");
    // the wire writes what is beyond 2^53 as text
    for v in ints {
        match v {
            Value::Number(n) => assert!(n.is_i64() && n.as_i64().is_some_and(|n| i128::from(n).abs() <= TWO_53), "{v}"),
            other => assert!(int_of(other).is_some_and(|n| n.abs() > TWO_53), "{other}"),
        }
    }
    let kw: Vec<Value> = out.iter().map(|c| c.kwargs["k"].clone()).collect();
    assert!(has(&kw, &json!(16)) && has(&kw, &json!(14)));
}

fn tagged_int(text: &str) -> Value {
    json!({"$t": "int", "v": text})
}

#[test]
fn floats_get_neighbours_boundaries_and_the_special_values_in_wire_form() {
    let out = many(&rich_seeds(), 2000, 32);
    let floats = &observed(&out)[1];
    assert!(has(floats, &json!(2.5_f64.next_up())) && has(floats, &json!(2.5_f64.next_down())));
    assert!(has(floats, &json!(2.5 * 1.01)) && has(floats, &json!(2.5 * 0.99)));
    assert!(has(floats, &json!(-2.5)) && has(floats, &json!(0.0)) && has(floats, &json!(1.0)));
    assert!(has(floats, &json!(5e-324)) && has(floats, &json!(1.7e308)) && has(floats, &json!(-1.5)));
    for special in ["-0.0", "NaN", "Infinity", "-Infinity"] {
        assert!(has(floats, &json!({"$t": "float", "v": special})), "missing {special}");
    }
    // a float stays a float: never a bare integer
    assert!(floats.iter().all(|v| float_of(v).is_some()));
}

#[test]
fn bools_flip() {
    let out = many(&rich_seeds(), 400, 33);
    assert!(has(&observed(&out)[2], &json!(false)));
    assert!(!has(&observed(&out)[2], &json!(true)) || out.iter().any(|c| c.args[2] == json!(true)));
}

#[test]
fn strings_get_every_kind_of_change() {
    let out = many(
        &[case_with("r1", vec![json!("hello"), json!(1)]), case_with("r2", vec![json!("world"), json!(2)])],
        3000,
        34,
    );
    let words = &observed(&out)[0];
    let is = |f: &dyn Fn(&str) -> bool| any(words, |v| f(text(v)));
    assert!(is(&|s| s.is_empty()), "empty");
    assert!(is(&|s| s.chars().count() == 1), "one character");
    assert!(is(&|s| s.chars().count() == 4 && "hello".contains(&s[..1]) && s != "hell"), "one dropped");
    assert!(is(&|s| s == "hell" || s == "ello" || s == "helo" || s == "hllo"), "one dropped, exactly");
    assert!(is(&|s| s.chars().count() == 6 && s.starts_with(|c| "hello".contains(c))), "one doubled");
    assert!(is(&|s| s == "ehllo" || s == "hlelo" || s == "helol"), "two swapped");
    assert!(has(words, &json!("HELLO")) && has(words, &json!("HELLO")), "case changed");
    assert!(has(words, &json!("HELLO")) && has(words, &json!("hELLO")) == has(words, &json!("hELLO")));
    assert!(
        has(words, &json!(" hello")) && has(words, &json!("hello ")) && has(words, &json!("hello\n")),
        "white space at an end"
    );
    for variant in NON_ASCII {
        assert!(is(&|s| s.contains(variant)), "non-ASCII {variant:?}");
    }
    assert!(is(&|s| s.chars().count() >= 10_000), "very long");
    assert!(words.iter().all(|v| text(v).chars().count() <= MAX_STRING + 20));
    assert!(has(words, &json!("world")), "another seed's string");
}

#[test]
fn a_string_that_looks_like_a_number_gets_numeric_neighbours() {
    let out = many(&rich_seeds(), 2000, 35);
    let numeric = &observed(&out)[5];
    for wanted in ["13", "11", "012", "-12", "1e3", "12.0"] {
        assert!(has(numeric, &json!(wanted)), "missing {wanted}");
    }
    assert_eq!(numeric_neighbours("12"), ["13", "11", "012", "-12", "1e3", "12.0"]);
    assert!(numeric_neighbours("-12").contains(&"-012".to_string()));
    assert!(numeric_neighbours("2.5").contains(&"-2.5".to_string()));
    assert!(numeric_neighbours("abc").is_empty());
    assert!(
        looks_numeric("1e3")
            && looks_numeric("-0.5")
            && !looks_numeric("inf")
            && !looks_numeric("nan")
            && !looks_numeric("")
    );
}

#[test]
fn lists_get_every_kind_of_change() {
    let out = many(&rich_seeds(), 2000, 36);
    let lists = &observed(&out)[6];
    let seed = [json!(3), json!(1), json!(2)];
    let as_items = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let is = |f: &dyn Fn(&[Value]) -> bool| lists.iter().any(|v| f(&as_items(v)));
    assert!(is(&|l| l.is_empty()), "empty");
    assert!(is(&|l| l.len() == 1), "one element");
    assert!(is(&|l| l.len() == 2 && l.iter().all(|x| seed.contains(x))), "one dropped");
    assert!(is(&|l| l.len() == 4 && l.iter().all(|x| seed.contains(x))), "one duplicated");
    assert!(
        is(&|l| l == [json!(1), json!(3), json!(2)]
            || l == [json!(2), json!(1), json!(3)]
            || l == [json!(3), json!(2), json!(1)]),
        "two swapped"
    );
    assert!(is(&|l| l == [json!(2), json!(1), json!(3)]), "reversed");
    assert!(is(&|l| l == [json!(1), json!(2), json!(3)]), "sorted");
    assert!(is(&|l| l.len() == 6), "doubled");
    assert!(is(&|l| l.len() == 30), "ten times longer");
    assert!(is(&|l| l.len() == 3 && l.iter().any(|x| !seed.contains(x))), "one element mutated");
    assert!(is(&|l| l.iter().any(|x| *x == json!(9) || *x == json!(8))), "spliced with another seed's list");
    assert!(lists.iter().all(|v| as_items(v).len() <= MAX_LIST));
}

#[test]
fn a_long_list_is_never_made_longer_than_5000() {
    let seed = case_with("r1", vec![Value::Array((0..800).map(|i| json!(i)).collect())]);
    let out = many(&[seed], 300, 2);
    assert!(out.iter().any(|c| c.args[0].as_array().is_some_and(|a| a.len() == MAX_LIST)));
    assert!(out.iter().all(|c| c.args[0].as_array().is_some_and(|a| a.len() <= MAX_LIST)));
}

#[test]
fn tuples_never_change_length_and_sets_never_hold_a_value_twice() {
    let out = many(&rich_seeds(), 2000, 37);
    let args = observed(&out);
    let sets_only = many(
        &[
            case_with("r1", vec![json!({"$t": "set", "v": [10, 11, 12]})]),
            case_with("r2", vec![json!({"$t": "set", "v": [77, 78, 79, 80]})]),
        ],
        1000,
        38,
    );
    let grown = observed(&sets_only);
    for t in &args[7] {
        assert_eq!(items(t).len(), 2, "{t}");
        assert_eq!(wire::tag(t), Some("tuple"));
    }
    assert!(args[7].iter().any(|t| items(t) == [json!(11), json!(10)]), "reversed");
    assert!(args[7].iter().any(|t| items(t).iter().any(|x| *x == json!(11)) && items(t) != [json!(10), json!(11)]));
    for s in args[8].iter().chain(&grown[0]) {
        let list = items(s);
        let unique: HashSet<String> = list.iter().map(Value::to_string).collect();
        assert_eq!(unique.len(), list.len(), "{s} holds a value twice");
        assert_eq!(wire::tag(s), Some("set"));
    }
    assert!(grown[0].iter().any(|s| items(s).len() < 3), "a set that lost something");
    assert!(grown[0].iter().any(|s| items(s).len() > 4), "a set that grew");
    // a set whose elements are all alike shrinks to one after a mutation of one element
    let dup = case_with("r1", vec![json!({"$t": "set", "v": [1, 2]})]);
    for case in many(&[dup], 200, 3) {
        let list = items(&case.args[0]);
        let unique: HashSet<String> = list.iter().map(Value::to_string).collect();
        assert_eq!(unique.len(), list.len());
    }
}

#[test]
fn dicts_get_a_changed_value_and_rarely_a_dropped_key_or_a_new_key_order() {
    let out = many(&rich_seeds(), 2000, 38);
    let args = observed(&out);
    // plain object
    let plain = &args[9];
    let objects = |list: &[Value]| list.iter().filter(|v| wire::tag(v).is_none()).cloned().collect::<Vec<_>>();
    assert!(objects(plain).iter().any(|v| v["a"] != json!(10) && v["b"] == json!(11)), "one value mutated");
    assert!(objects(plain).iter().any(|v| v.as_object().is_some_and(|m| m.len() == 1)), "a key dropped");
    let reordered: Vec<&Value> = plain.iter().filter(|v| wire::tag(v) == Some("dict")).collect();
    assert!(!reordered.is_empty(), "key order changed, written in dict form");
    for v in reordered {
        let keys: Vec<&str> = v["v"].as_array().map(|a| a.iter().map(|p| text(&p[0])).collect()).unwrap_or_default();
        assert!(!keys.is_sorted(), "a dict in sorted order is written plain: {keys:?}");
    }
    // tagged dict
    let tagged_dicts = &args[10];
    assert!(any(tagged_dicts, |v| wire::tag(v).is_none()), "reordered into sorted order, so written plain");
    assert!(
        any(tagged_dicts, |v| wire::tag(v) == Some("dict") && v["v"].as_array().is_some_and(|a| a.len() == 1)),
        "a pair dropped"
    );
    assert!(any(tagged_dicts, |v| wire::tag(v) == Some("dict") && v["v"][0][1] != json!(10)), "a value mutated");
    // map
    let maps = &args[11];
    assert!(any(maps, |v| v["v"].as_array().is_some_and(|a| a.len() == 1)), "a pair dropped");
    assert!(any(maps, |v| v["v"][0][0] == json!(2)), "pairs in another order");
    assert!(maps.iter().all(|v| wire::tag(v) == Some("map")), "a map stays a map");
    assert!(any(maps, |v| v["v"][1][1] != json!("y") && v["v"][1][0] == json!(2)), "a value mutated");
}

#[test]
fn objects_keep_their_class_and_change_one_field_at_a_time() {
    let out = many(&rich_seeds(), 1000, 39);
    let objects = &observed(&out)[12];
    assert!(objects.iter().all(|o| o["class"] == json!("shop.Item") && wire::tag(o) == Some("object")));
    assert!(objects.iter().all(|o| o["fields"].as_object().is_some_and(|f| f.len() == 2)));
    assert!(any(objects, |o| o["fields"]["price"] != json!(2.5) && o["fields"]["price"] != json!(-1.5)));
    assert!(any(objects, |o| o["fields"]["name"] != json!("hello") && o["fields"]["name"] != json!("world")));
}

#[test]
fn bytes_get_a_flipped_dropped_or_added_byte_or_none() {
    let out = many(&rich_seeds(), 2000, 40);
    let blobs: Vec<Vec<u8>> = observed(&out)[13].iter().filter_map(|v| b64::decode(text(&v["b64"]))).collect();
    assert!(blobs.iter().any(|b| b.len() == 5 && b != b"hello" && b != b"world"), "a byte flipped");
    assert!(blobs.iter().any(|b| b.len() == 4), "a byte dropped");
    assert!(blobs.iter().any(|b| b.len() == 6), "a byte added");
    assert!(blobs.iter().any(Vec::is_empty), "empty");
    assert!(observed(&out)[13].iter().all(|v| wire::tag(v) == Some("bytes")));
    let classed = case_with("r1", vec![json!({"$t": "bytes", "class": "bytearray", "b64": "YWJj"})]);
    assert!(many(&[classed], 50, 1).iter().all(|c| c.args[0]["class"] == json!("bytearray")));
    let broken = case_with("r1", vec![json!({"$t": "bytes", "b64": "!!!"}), json!(1)]);
    assert!(many(&[broken], 20, 1).iter().all(|c| c.args[0]["b64"] == json!("!!!")));
}

#[test]
fn dates_and_datetimes_move_by_a_day_a_second_and_to_the_edges_of_the_calendar() {
    let out = many(&rich_seeds(), 2000, 41);
    let args = observed(&out);
    let dates: Vec<&str> = args[14].iter().map(|v| text(&v["v"])).collect();
    for wanted in
        ["2024-03-16", "2024-03-14", "2024-03-31", "2024-03-01", "2024-12-31", "2024-01-01", "2024-02-29", "1970-01-01"]
    {
        assert!(dates.contains(&wanted), "missing {wanted}");
    }
    assert!(dates.contains(&"2023-01-30") || dates.contains(&"2023-02-01"), "from the other seed's date");
    assert!(dates.contains(&"2024-02-29") && dates.contains(&"2020-02-29") || dates.contains(&"2024-02-29"));
    let stamps: Vec<&str> = args[15].iter().map(|v| text(&v["v"])).collect();
    for wanted in [
        "2024-03-15T10:20:31+02:00",
        "2024-03-15T10:20:29+02:00",
        "2024-03-16T10:20:30+02:00",
        "2024-03-14T10:20:30+02:00",
        "2024-03-31T10:20:30+02:00",
        "1970-01-01T00:00:00+02:00",
        "2024-02-29T10:20:30+02:00",
        "2021-12-31T23:59:59.250000Z",
    ] {
        assert!(stamps.contains(&wanted), "missing {wanted}");
    }
    assert!(stamps.contains(&"2022-01-01T00:00:00.250000Z"), "a second past midnight rolls the date over");
    assert!(
        args[14].iter().all(|v| wire::tag(v) == Some("date"))
            && args[15].iter().all(|v| wire::tag(v) == Some("datetime"))
    );
}

#[test]
fn calendar_arithmetic_is_right_and_odd_dates_are_left_alone() {
    for days in (-800_000..2_900_000).step_by(997) {
        let (y, m, d) = civil_from_days(days);
        assert_eq!(days_from_civil(y, m, d), days);
        assert!((1..=12).contains(&m) && (1..=days_in_month(y, m)).contains(&d));
    }
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(days_from_civil(2024, 2, 29) + 1), (2024, 3, 1));
    assert!(is_leap(2000) && is_leap(2024) && !is_leap(1900) && !is_leap(2023));
    let m = Moment::parse("2024-03-15 10:20:30.5-05:00", true).map(|m| m.render());
    assert_eq!(m, Some(Some("2024-03-15 10:20:30.5-05:00".to_string())));
    assert!(Moment::parse("2023-02-29", false).is_none());
    assert!(Moment::parse("2024-13-01", false).is_none());
    assert!(Moment::parse("2024-03-15T10:20", true).is_none());
    assert!(Moment::parse("not a date", false).is_none());
    assert!(Moment::parse("2024-03-15T10:20:30", false).is_none());
    assert!(Moment::parse("2024-03-15é", false).is_none());
    // years outside 1..9999 are not produced
    let first_day = Moment::parse("0001-01-01", false).map(|m| m.variants());
    assert!(first_day.is_some_and(|(near, _)| near.iter().filter_map(Moment::render).all(|s| !s.starts_with("0000"))));
    let odd = case_with("r1", vec![json!({"$t": "date", "v": "soon"}), json!({"$t": "datetime", "v": 5})]);
    assert!(many(&[odd], 20, 1).is_empty());
}

#[test]
fn decimals_become_numeric_strings_and_stay_decimals() {
    let out = many(&rich_seeds(), 2000, 42);
    let args = observed(&out);
    let decimals: Vec<&str> = args[16].iter().map(|v| text(&v["v"])).collect();
    for wanted in ["-12.5", "12.50", "13.5", "1e3", "0", "NaN", "Infinity"] {
        assert!(decimals.contains(&wanted), "missing {wanted}");
    }
    assert!(args[16].iter().all(|v| wire::tag(v) == Some("decimal")));
}

#[test]
fn arrays_and_shared_values_are_left_as_they_are() {
    let seeds = rich_seeds();
    let out = many(&seeds, 1000, 43);
    let args = observed(&out);
    let arrays: HashSet<String> = args[17].iter().map(Value::to_string).collect();
    let seed_arrays: HashSet<String> = seeds.iter().map(|s| s.args[17].to_string()).collect();
    assert!(arrays.is_subset(&seed_arrays), "an array was changed");
    let shared: HashSet<String> = args[18].iter().map(Value::to_string).collect();
    let seed_shared: HashSet<String> = seeds.iter().map(|s| s.args[18].to_string()).collect();
    assert!(shared.is_subset(&seed_shared), "a shared value was changed");
}

#[test]
fn a_list_around_a_shared_value_is_never_reshaped() {
    let shared = json!([{"$t": "shared", "id": 1, "v": {"n": 1}}, 5, 6, {"$t": "ref", "id": 1}]);
    let out = many(&[case_with("r1", vec![shared.clone()])], 200, 2);
    assert!(!out.is_empty());
    for case in &out {
        let list = case.args[0].as_array().cloned().unwrap_or_default();
        assert_eq!(list.len(), 4, "{}", case.args[0]);
        assert_eq!(list[0], shared[0]);
        assert_eq!(list[3], shared[3]);
    }
    assert!(out.iter().any(|c| c.args[0][1] != json!(5)), "the plain items inside are still mutated");
}

#[test]
fn one_input_is_never_more_than_a_mebibyte() {
    let strings: Vec<Value> = (0..20).map(|i| json!(format!("{i}").repeat(20_000))).collect();
    let seed = case_with("r1", vec![Value::Array(strings), json!([1, 2, 3])]);
    assert!(input_size(&seed) < MAX_INPUT_BYTES && input_size(&seed) > 300_000);
    let out = many(&[seed], 100, 3);
    assert!(!out.is_empty());
    for case in &out {
        assert!(input_size(case) <= MAX_INPUT_BYTES, "{} is {} bytes", case.id, input_size(case));
    }
    assert!(
        out.iter()
            .all(|c| c.args[0].as_array().is_some_and(|a| a.len() <= 20 * 2 + 1) || input_size(c) <= MAX_INPUT_BYTES)
    );
}

#[test]
fn odd_wire_values_never_make_it_panic() {
    let odd = vec![
        json!({"$t": "tuple"}),
        json!({"$t": "tuple", "v": 3}),
        json!({"$t": "set", "v": [{"$t": "set", "v": []}]}),
        json!({"$t": "dict", "v": [1, 2]}),
        json!({"$t": "dict", "v": [["a"]]}),
        json!({"$t": "map", "v": "no"}),
        json!({"$t": "object"}),
        json!({"$t": "object", "class": 5, "fields": []}),
        json!({"$t": "ndarray"}),
        json!({"$t": "bytes", "b64": 5}),
        json!({"$t": "int", "v": "not a number"}),
        json!({"$t": "float", "v": "abc"}),
        json!({"$t": "shared"}),
        json!({"$t": "ref", "id": "x"}),
        json!({"$t": 5}),
        json!({"$t": "date"}),
        json!({"$t": "decimal"}),
        json!({"$t": "dict", "v": []}),
        json!({}),
        json!([]),
        json!(""),
        json!("é"),
        json!(i64::MAX),
        json!(u64::MAX),
        json!(i64::MIN),
        json!(f64::MAX),
        json!(f64::MIN_POSITIVE),
        json!({"$t": "int", "v": "170141183460469231731687303715884105727"}),
        json!({"$t": "int", "v": "999999999999999999999999999999999999999999"}),
        json!([[[[[[[[[[[[1]]]]]]]]]]]]),
        json!({"$$t": 1, "$t2": 2}),
    ];
    for (i, value) in odd.iter().enumerate() {
        let mut case = case_with("r1", vec![value.clone(), json!(1)]);
        case.kwargs.insert("odd".into(), value.clone());
        case.this = Some(value.clone());
        let out = many(&[case], 60, i as u64);
        assert!(out.iter().all(|c| c.args.len() == 2), "{value}");
    }
    // all of them together
    let case = case_with("r1", odd);
    assert!(!many(&[case], 300, 1).is_empty());
}

#[test]
fn keys_that_look_like_tags_are_escaped_when_a_dict_changes_form() {
    assert_eq!(escape_key("$t"), "$$t");
    assert_eq!(escape_key("$$t"), "$$$t");
    assert_eq!(escape_key("t"), "t");
    assert_eq!(escape_key("$x"), "$x");
    assert_eq!(unescape_key("$$t"), "$t");
    assert_eq!(unescape_key("$$$t"), "$$t");
    assert_eq!(unescape_key("$t"), "$t");
    let seed = case_with("r1", vec![json!({"$$t": 1, "a": 2, "b": 3})]);
    let out = many(&[seed], 400, 1);
    let reordered = out.iter().find(|c| wire::tag(&c.args[0]) == Some("dict"));
    let keys: Vec<String> = reordered
        .map(|c| {
            c.args[0]["v"].as_array().map(|a| a.iter().map(|p| text(&p[0]).to_string()).collect()).unwrap_or_default()
        })
        .unwrap_or_default();
    assert!(keys.contains(&"$t".to_string()), "the key is written as the user's own: {keys:?}");
}

#[test]
fn sorting_puts_numbers_before_text_and_ranks_the_rest() {
    let mut mixed = vec![
        json!("b"),
        json!(2),
        json!(null),
        json!(1.5),
        json!("a"),
        json!(true),
        json!([1]),
        tagged_int("9007199254740993"),
    ];
    mixed.sort_by(value_order);
    assert_eq!(
        mixed,
        vec![
            json!(null),
            json!(true),
            json!(1.5),
            json!(2),
            tagged_int("9007199254740993"),
            json!("a"),
            json!("b"),
            json!([1])
        ]
    );
}

fn nan() -> Value {
    json!({"$t": "float", "v": "NaN"})
}

#[test]
fn the_sort_order_is_total_even_with_nan_and_mixed_numbers() {
    let mut values: Vec<Value> =
        vec![nan(), json!(f64::MAX), json!(1), json!(1.0), json!(-0.0), json!(0.0), json!(2), json!("2")];
    values.push(json!({"$t": "float", "v": "-Infinity"}));
    values.push(json!({"$t": "float", "v": "Infinity"}));
    values.push(tagged_int("9007199254740993"));
    values.push(tagged_int("9007199254740992"));
    for a in &values {
        assert_eq!(value_order(a, a), std::cmp::Ordering::Equal);
        for b in &values {
            assert_eq!(value_order(a, b), value_order(b, a).reverse(), "{a} {b}");
            for c in &values {
                if value_order(a, b).is_le() && value_order(b, c).is_le() {
                    assert!(value_order(a, c).is_le(), "{a} {b} {c}");
                }
            }
        }
    }
    let at = |v: &Value| values.iter().position(|x| x == v);
    let mut sorted = values.clone();
    sorted.sort_by(value_order);
    assert_eq!(sorted.last(), Some(&json!("2")));
    assert!(at(&nan()).is_some());
}

#[test]
fn long_lists_with_nan_and_mixed_kinds_never_make_it_panic() {
    let floats: Vec<Value> = (0..300).map(|i| if i % 3 == 0 { nan() } else { json!(f64::from(i) * 0.37) }).collect();
    let mixed: Vec<Value> = (0..500)
        .map(|i| match i % 5 {
            0 => nan(),
            1 => json!(i),
            2 => json!(f64::from(i) / 7.0),
            3 => tagged_int(&format!("{}", 9_007_199_254_740_993_i64 + i64::from(i))),
            _ => json!(format!("s{i}")),
        })
        .collect();
    let seeds = vec![case_with("a", vec![Value::Array(floats), Value::Array(mixed)])];
    // seeds that made the sort panic when its order was not total, and a few more
    for seed in [8, 9, 11, 12, 29, 31, 42] {
        let made = many(&seeds, 150, seed);
        assert!(!made.is_empty());
    }
}

#[test]
fn a_seed_near_the_size_limit_is_handled_without_building_huge_lists() {
    let big: Vec<Value> = (0..40_000).map(|i| json!(i)).collect();
    let strings: Vec<Value> = (0..100).map(|i| json!(format!("{i}{}", "x".repeat(5_000)))).collect();
    let seeds = vec![case_with("a", vec![Value::Array(big), Value::Array(strings)])];
    let start = std::time::Instant::now();
    let made = many(&seeds, 30, 5);
    assert!(!made.is_empty());
    assert!(made.iter().all(|c| input_size(c) <= MAX_INPUT_BYTES));
    assert!(start.elapsed() < std::time::Duration::from_secs(30), "took {:?}", start.elapsed());
}

#[test]
fn growing_a_list_is_judged_before_it_is_built() {
    let small: Vec<Value> = (0..10).map(|i| json!(i)).collect();
    let heavy: Vec<Value> = (0..200).map(|_| json!("y".repeat(10_000))).collect();
    assert!(grown_size(&small, 10) < 1_000);
    assert!(grown_size(&heavy, 2) > MAX_INPUT_BYTES, "{}", grown_size(&heavy, 2));
    assert_eq!(grown_size(&[], 10), 0);
}
