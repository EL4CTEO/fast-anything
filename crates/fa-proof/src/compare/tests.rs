use super::*;
use fa_core::config::CompareRule;
use serde_json::json;

fn exact() -> Rules {
    Rules::default()
}

fn within(t: f64) -> Rules {
    Rules { float_tolerance: t, ..Rules::default() }
}

fn any_order() -> Rules {
    Rules { unordered: true, ..Rules::default() }
}

fn ignoring(paths: &[&str]) -> Rules {
    Rules { ignore: paths.iter().map(|p| (*p).to_string()).collect(), ..Rules::default() }
}

fn diff(a: &Value, b: &Value, rules: &Rules) -> Option<ValueDiff> {
    first_difference(a, b, rules)
}

fn assert_same(a: &Value, b: &Value, rules: &Rules) {
    assert_eq!(diff(a, b, rules), None, "{a} vs {b}");
}

fn assert_differ(a: &Value, b: &Value, rules: &Rules) -> ValueDiff {
    diff(a, b, rules).unwrap_or_else(|| panic!("{a} and {b} should differ"))
}

fn tagged_float(text: &str) -> Value {
    json!({"$t": "float", "v": text})
}

fn big(text: &str) -> Value {
    json!({"$t": "int", "v": text})
}

fn tuple(items: Value) -> Value {
    json!({"$t": "tuple", "v": items})
}

fn set(items: Value) -> Value {
    json!({"$t": "set", "v": items})
}

fn dict(pairs: Value) -> Value {
    json!({"$t": "dict", "v": pairs})
}

fn shared(id: u64, v: Value) -> Value {
    json!({"$t": "shared", "id": id, "v": v})
}

fn reference(id: u64) -> Value {
    json!({"$t": "ref", "id": id})
}

// ------------------------------------------------------------------------------------ rules

#[test]
fn rules_start_from_the_default_tolerance_and_every_matching_rule_adds_to_them() {
    let rule = |target: &str| CompareRule { target: target.into(), ..CompareRule::default() };
    let config = CompareConfig {
        float_tolerance: 1e-6,
        rules: vec![
            CompareRule { unordered: true, ignore: vec!["$.created_at".into()], ..rule("shop/orders.py::*") },
            CompareRule { float_tolerance: Some(1e-9), ignore: vec!["$[*].id".into()], ..rule("**::Cart.total") },
            CompareRule { exception_message: true, float_tolerance: Some(0.5), ..rule("billing/**") },
            CompareRule { float_tolerance: Some(0.25), ..rule("shop/orders.py::Cart.total") },
        ],
    };
    let plain = Rules::for_target(&config, "other/file.py::f");
    assert_eq!(plain, Rules { float_tolerance: 1e-6, ..Rules::default() });
    assert_eq!(plain.describe(), "floats within 1e-6");

    let total = Rules::for_target(&config, "shop/orders.py::Cart.total");
    assert!(total.unordered && !total.exception_message);
    assert_eq!(total.ignore, vec!["$.created_at".to_string(), "$[*].id".to_string()]);
    assert_eq!(total.float_tolerance, 0.25, "the last tolerance given wins");

    let bill = Rules::for_target(&config, "billing/run.py::charge");
    assert!(bill.exception_message && !bill.unordered);
    assert_eq!(bill.float_tolerance, 0.5);

    let only_second = Rules::for_target(&config, "lib/Cart.py::Cart.total");
    assert_eq!(only_second.float_tolerance, 1e-9);
    assert_eq!(only_second.ignore, vec!["$[*].id".to_string()]);
}

#[test]
fn rules_ignore_a_tolerance_that_is_not_a_usable_number() {
    let config = CompareConfig { float_tolerance: f64::NAN, rules: vec![] };
    assert_eq!(Rules::for_target(&config, "a.py::f").float_tolerance, 0.0);
    let config = CompareConfig { float_tolerance: -1.0, rules: vec![] };
    assert_eq!(Rules::for_target(&config, "a.py::f").describe(), "exactly");
}

#[test]
fn rules_describe_themselves_in_one_plain_line() {
    assert_eq!(exact().describe(), "exactly");
    let rules = Rules {
        float_tolerance: 1e-9,
        unordered: true,
        ignore: vec!["$.created_at".into()],
        exception_message: false,
        ordered_sets: false,
        distinct_bigint: false,
    };
    assert_eq!(rules.describe(), "floats within 1e-9, lists in any order, ignoring $.created_at");
    assert_eq!(within(0.01).describe(), "floats within 0.01");
    let more = Rules { exception_message: true, ignore: vec!["$.a".into(), "$.b".into()], ..exact() };
    assert_eq!(more.describe(), "exception messages must match, ignoring $.a, $.b");
}

// ----------------------------------------------------------------------------------- numbers

#[test]
fn an_integer_and_a_float_are_different_values_unless_a_tolerance_is_set() {
    assert_same(&json!(1), &json!(1), &exact());
    assert_same(&json!(1.5), &json!(1.5), &exact());
    let d = assert_differ(&json!(1), &json!(1.0), &exact());
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$", "1", "1.0"));
    assert_differ(&json!(1.0), &json!(1), &exact());
    assert_same(&json!(1), &json!(1.0), &within(1e-9));
    assert_differ(&json!(1), &json!(1.1), &within(1e-9));
    assert_differ(&json!(2), &json!(3), &within(0.1));
}

#[test]
fn floats_are_exact_by_default_and_the_special_ones_have_their_own_rules() {
    assert_differ(&json!(0.1 + 0.2), &json!(0.3), &exact());
    assert_same(&tagged_float("NaN"), &tagged_float("NaN"), &exact());
    assert_differ(&tagged_float("NaN"), &json!(1.0), &exact());
    assert_same(&tagged_float("Infinity"), &tagged_float("Infinity"), &exact());
    assert_differ(&tagged_float("Infinity"), &tagged_float("-Infinity"), &exact());
    assert_same(&tagged_float("-0.0"), &tagged_float("-0.0"), &exact());
    assert_differ(&tagged_float("-0.0"), &json!(0.0), &exact());
    assert_differ(&json!(0.0), &tagged_float("-0.0"), &exact());
    // with a tolerance, zero and minus zero are within any distance of each other
    assert_same(&tagged_float("-0.0"), &json!(0.0), &within(1e-9));
}

#[test]
fn a_tolerance_is_relative_to_the_larger_number() {
    let t = within(1e-9);
    assert_same(&json!(1.0), &json!(1.0 + 5e-10), &t);
    assert_differ(&json!(1.0), &json!(1.0 + 5e-9), &t);
    assert_same(&json!(1e12), &json!(1e12 + 100.0), &t);
    assert_differ(&json!(1e12), &json!(1e12 + 5000.0), &t);
    assert_same(&json!(1e-12), &json!(1e-12 * (1.0 + 5e-10)), &t);
    assert_differ(&json!(0.0), &json!(1e-300), &t);
    assert_same(&tagged_float("NaN"), &tagged_float("NaN"), &t);
    assert_differ(&tagged_float("NaN"), &json!(1.0), &t);
    assert_same(&tagged_float("Infinity"), &tagged_float("Infinity"), &t);
    assert_differ(&tagged_float("Infinity"), &json!(1e308), &t);
    assert_differ(&tagged_float("Infinity"), &tagged_float("-Infinity"), &t);
    assert_differ(&json!(1.7e308), &json!(-1.7e308), &t);
}

#[test]
fn a_tolerance_applies_at_any_depth() {
    let a = json!({"rows": [[1.0, 2.0], [3.0, 4.0]]});
    let b = json!({"rows": [[1.0, 2.0], [3.0, 4.0 + 1e-12]]});
    assert_differ(&a, &b, &exact());
    assert_same(&a, &b, &within(1e-9));
    let c = json!({"rows": [[1.0, 2.0], [3.0, 5.0]]});
    assert_eq!(assert_differ(&a, &c, &within(1e-9)).path, "$.rows[1][1]");
}

#[test]
fn big_integers_compare_by_value_and_equal_a_plain_integer_of_the_same_value() {
    assert_same(&big("123456789012345678901234567890"), &big("123456789012345678901234567890"), &exact());
    assert_differ(&big("123456789012345678901234567890"), &big("123456789012345678901234567891"), &exact());
    assert_same(&big("42"), &json!(42), &exact());
    assert_same(&json!(42), &big("+0042"), &exact());
    assert_same(&big("-0"), &json!(0), &exact());
    assert_differ(&big("42"), &json!(43), &exact());
    assert_differ(&big("9007199254740993"), &json!(9007199254740992_i64), &exact());
    assert_differ(&big("42"), &json!(42.0), &exact());
    assert_same(&big("42"), &json!(42.0), &within(1e-9));
}

#[test]
fn node_bigint_is_not_a_number_in_returns_mutations_or_map_keys() {
    let node = Rules { distinct_bigint: true, ordered_sets: true, ..exact() };
    let map = |k: Value| json!({"$t":"map", "v":[[k,"row"]]});
    let before = returned(big("42"));
    let after = returned(json!(42));
    for r in [&node, &Rules { unordered: true, float_tolerance: 1e-6, ..node.clone() }] {
        let mismatch = must(compare(&before, &after, r));
        assert_eq!(mismatch.kind, FailureKind::Result);
        assert_ne!(mismatch.expected, mismatch.got);
        assert_differ(&json!([42]), &json!([big("42")]), r);
        assert_differ(&big("42"), &json!(42.0), r);
        assert_differ(&map(big("42")), &map(json!(42)), r);
        assert_same(&big("42"), &big("42"), r);
        let mutation = |v| Answer { args_after: Some(vec![v]), ..returned(json!(null)) };
        assert_eq!(must(compare(&mutation(big("42")), &mutation(json!(42)), r)).kind, FailureKind::Mutation);
    }
    // Both keys can coexist in one JavaScript Map.
    let first = json!({"$t":"map", "v":[[42,0],[big("42"),0]]});
    let second = json!({"$t":"map", "v":[[big("42"),0],[42,0]]});
    assert_same(&first, &second, &Rules { unordered: true, ..node });
    // Other runtimes use the tag to store a wide integer, with no change of type.
    assert_same(&map(big("42")), &map(json!(42)), &exact());
}

#[test]
fn a_finite_integer_is_not_infinity_when_the_conversion_overflows() {
    let large = big(&"9".repeat(400));
    assert_differ(&large, &tagged_float("Infinity"), &within(1e-9));
    assert_same(&large, &large, &within(1e-9));
}

#[test]
fn strings_bools_and_nulls_are_exact() {
    assert_same(&json!("é"), &json!("é"), &exact());
    assert_differ(&json!("e\u{301}"), &json!("é"), &exact());
    assert_differ(&json!("a"), &json!("A"), &exact());
    assert_differ(&json!(true), &json!(false), &exact());
    assert_differ(&json!(true), &json!(1), &exact());
    assert_differ(&json!(null), &json!(0), &exact());
    assert_differ(&json!(null), &json!("null"), &exact());
    assert_same(&json!(null), &json!(null), &exact());
    assert_differ(&json!(""), &json!(null), &exact());
}

// ------------------------------------------------------------------------------------- lists

#[test]
fn lists_need_the_same_length_and_order_and_the_diff_names_the_place() {
    assert_same(&json!([1, 2, 3]), &json!([1, 2, 3]), &exact());
    assert_same(&json!([]), &json!([]), &exact());
    let d = assert_differ(&json!([1, 2, 3]), &json!([1, 3, 2]), &exact());
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$[1]", "2", "3"));
    let d = assert_differ(&json!([1, 2, 3]), &json!([1, 2]), &exact());
    assert_eq!(d.path, "$");
    assert_eq!(d.expected, "3 items: [1, 2, 3]");
    assert_eq!(d.got, "2 items: [1, 2]");
    let d = assert_differ(&json!([1]), &json!([1, 2]), &exact());
    assert_eq!((d.expected.as_str(), d.got.as_str()), ("1 item: [1]", "2 items: [1, 2]"));
}

#[test]
fn a_difference_deep_inside_is_named_by_its_whole_path() {
    let a = json!({"items": [{"price": 1}, {"price": 2}, {"price": 3}, {"price": 4.5, "tags": ["x"]}]});
    let mut b = a.clone();
    b["items"][3]["price"] = json!(4.75);
    let d = assert_differ(&a, &b, &exact());
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$.items[3].price", "4.5", "4.75"));
    let mut c = a.clone();
    c["items"][3]["tags"][0] = json!("y");
    assert_eq!(assert_differ(&a, &c, &exact()).path, "$.items[3].tags[0]");
    let dd = dict(json!([["a b", {"$t": "tuple", "v": [1, 2]}]]));
    let ee = dict(json!([["a b", {"$t": "tuple", "v": [1, 3]}]]));
    assert_eq!(assert_differ(&dd, &ee, &exact()).path, "$[\"a b\"][1]");
}

#[test]
fn a_list_never_equals_a_tuple() {
    assert_differ(&json!([1, 2]), &tuple(json!([1, 2])), &exact());
    assert_differ(&tuple(json!([1, 2])), &json!([1, 2]), &exact());
    assert_same(&tuple(json!([1, 2])), &tuple(json!([1, 2])), &exact());
    assert_differ(&tuple(json!([1, 2])), &tuple(json!([2, 1])), &exact());
    assert_differ(&tuple(json!([1, 2])), &tuple(json!([1, 2, 3])), &exact());
    assert_differ(&json!([1, 2]), &tuple(json!([1, 2])), &any_order());
    assert_same(&tuple(json!([1, 2])), &tuple(json!([2, 1])), &any_order());
}

#[test]
fn unordered_lists_are_the_same_bag() {
    let r = any_order();
    assert_same(&json!([3, 1, 2]), &json!([1, 2, 3]), &r);
    assert_same(&json!([1, 1, 2]), &json!([1, 2, 1]), &r);
    assert_differ(&json!([1, 1, 2]), &json!([1, 2, 2]), &r);
    assert_differ(&json!([1, 2]), &json!([1, 2, 2]), &r);
    assert_differ(&json!([1, 2, 3]), &json!([1, 2]), &r);
    assert_differ(&json!([1, 2]), &json!([1, 2.0]), &r);
    let d = assert_differ(&json!([1, 2, 3]), &json!([1, 2, 4]), &r);
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$[2]", "3", "4"));
    let d = assert_differ(&json!([1, 2]), &json!([1, 2, 9]), &r);
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$[2]", "(no equal item on this side)", "9"));
    let d = assert_differ(&json!([1, 2, 7]), &json!([1, 2]), &r);
    assert_eq!((d.expected.as_str(), d.got.as_str()), ("7", "(no equal item on this side)"));
}

#[test]
fn unordered_applies_to_lists_inside_lists_and_inside_dicts() {
    let r = any_order();
    let a = json!({"rows": [[1, 2], [3, 4]], "tags": ["x", "y"]});
    let b = json!({"tags": ["y", "x"], "rows": [[4, 3], [2, 1]]});
    assert_same(&a, &b, &r);
    assert_differ(&a, &b, &exact());
    let c = json!({"tags": ["y", "x"], "rows": [[4, 3], [2, 9]]});
    assert_differ(&a, &c, &r);
}

#[test]
fn unordered_with_a_tolerance_matches_items_one_to_one() {
    let r = Rules { unordered: true, float_tolerance: 1e-6, ..Rules::default() };
    assert_same(&json!([1.0, 2.0, 3.0]), &json!([3.0000000001, 1.0, 2.0]), &r);
    assert_differ(&json!([1.0, 2.0, 3.0]), &json!([3.1, 1.0, 2.0]), &r);
    // two items near the same value need two partners
    assert_differ(&json!([1.0, 1.0000001]), &json!([1.0, 2.0]), &r);
    assert_same(&json!([[1.0, "a"], [2.0, "b"]]), &json!([[2.0, "b"], [1.0000000001, "a"]]), &r);
    // a chain of near values that a first-fit match would get wrong
    let wide = Rules { unordered: true, float_tolerance: 0.1, ..Rules::default() };
    assert_same(&json!([10.0, 11.0]), &json!([11.5, 10.5]), &wide);
    assert_same(&json!([10.0, 11.0]), &json!([10.6, 11.6]), &wide);
    assert_differ(&json!([1.0]), &json!([1.0, 1.0]), &r);
}

#[test]
fn a_big_bag_with_a_tolerance_is_compared_in_order_and_says_so() {
    let r = Rules { unordered: true, float_tolerance: 1e-6, ..Rules::default() };
    let a: Vec<Value> = (0..2500).map(|i| json!(f64::from(i))).collect();
    let mut b = a.clone();
    b.reverse();
    let d = assert_differ(&Value::Array(a.clone()), &Value::Array(b), &r);
    assert!(d.got.contains("compared in order"), "{}", d.got);
    assert!(d.got.chars().count() <= 240);
    // the same big list in the same order is fine
    assert_same(&Value::Array(a.clone()), &Value::Array(a), &r);
}

#[test]
fn sets_are_always_bags_and_frozen_is_part_of_the_type() {
    assert_same(&set(json!([1, 2, 3])), &set(json!([3, 2, 1])), &exact());
    assert_differ(&set(json!([1, 2, 3])), &set(json!([1, 2, 4])), &exact());
    assert_differ(&set(json!([1, 2])), &set(json!([1, 2, 3])), &exact());
    assert_differ(&set(json!([1, 2])), &json!([1, 2]), &exact());
    let frozen = json!({"$t": "set", "v": [1, 2], "frozen": true});
    assert_differ(&set(json!([1, 2])), &frozen, &exact());
    assert_same(&frozen, &json!({"$t": "set", "v": [2, 1], "frozen": true}), &exact());
    assert_same(&set(json!([1.0, 2.0])), &set(json!([2.0000000001, 1.0])), &within(1e-6));
}

// ------------------------------------------------------------------------------------- dicts

#[test]
fn a_plain_object_is_a_dict_with_sorted_keys() {
    assert_same(&json!({"a": 1, "b": 2}), &json!({"b": 2, "a": 1}), &exact());
    assert_differ(&json!({"a": 1}), &json!({"a": 1, "b": 2}), &exact());
    assert_differ(&json!({"a": 1, "b": 2}), &json!({"a": 1}), &exact());
    assert_differ(&json!({"a": 1}), &json!({"a": 2}), &exact());
    let d = assert_differ(&json!({"a": 1}), &json!({"a": 1, "b": 2}), &exact());
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$.b", "(missing)", "2"));
    let d = assert_differ(&json!({"a": 1, "b": 2}), &json!({"a": 1}), &exact());
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$.b", "2", "(missing)"));
}

#[test]
fn the_key_order_of_a_dict_is_part_of_its_value() {
    let sorted = dict(json!([["a", 1], ["b", 2]]));
    let reversed = dict(json!([["b", 2], ["a", 1]]));
    assert_same(&sorted, &json!({"a": 1, "b": 2}), &exact());
    let d = assert_differ(&reversed, &json!({"a": 1, "b": 2}), &exact());
    assert_eq!(
        (d.path.as_str(), d.expected.as_str(), d.got.as_str()),
        ("$", "keys in this order: \"b\", \"a\"", "keys in this order: \"a\", \"b\"")
    );
    assert_differ(&json!({"a": 1, "b": 2}), &reversed, &exact());
    assert_same(&reversed, &dict(json!([["b", 2], ["a", 1]])), &exact());
    assert_differ(&reversed, &dict(json!([["b", 2], ["a", 2]])), &exact());
    // the order stops mattering when the rules say so
    assert_same(&reversed, &json!({"a": 1, "b": 2}), &any_order());
    assert_differ(&reversed, &dict(json!([["b", 2], ["a", 2]])), &any_order());
}

#[test]
fn a_map_compares_pairs_in_order_and_unordered_relaxes_the_order() {
    let m = |pairs: Value| json!({"$t": "map", "v": pairs});
    assert_same(&m(json!([[1, "a"], [2, "b"]])), &m(json!([[1, "a"], [2, "b"]])), &exact());
    let d = assert_differ(&m(json!([[1, "a"], [2, "b"]])), &m(json!([[2, "b"], [1, "a"]])), &exact());
    assert!(d.expected.contains('1') && d.got.contains('2'), "{d:?}");
    assert_same(&m(json!([[1, "a"], [2, "b"]])), &m(json!([[2, "b"], [1, "a"]])), &any_order());
    assert_differ(&m(json!([[1, "a"], [2, "b"]])), &m(json!([[2, "b"], [1, "z"]])), &any_order());
    assert_differ(&m(json!([[1, "a"]])), &m(json!([[1.0, "a"]])), &exact());
    assert_differ(&m(json!([[1, "a"]])), &dict(json!([["1", "a"]])), &exact());
    let tuple_keys = |a: i64, b: i64| m(json!([[{"$t": "tuple", "v": [a, b]}, "x"]]));
    assert_same(&tuple_keys(1, 2), &tuple_keys(1, 2), &exact());
    assert_differ(&tuple_keys(1, 2), &tuple_keys(1, 3), &exact());
    let d = assert_differ(&m(json!([[1, "a"], [2, "b"]])), &m(json!([[1, "a"], [2, "c"]])), &exact());
    assert_eq!(d.path, "$[2]");
    assert_differ(&m(json!([[1, "a"]])), &m(json!([[1, "a"], [2, "b"]])), &exact());
}

#[test]
fn an_object_needs_the_same_class_and_fields_in_any_order() {
    let cart = |class: &str, fields: Value| json!({"$t": "object", "class": class, "fields": fields});
    assert_same(&cart("shop.Cart", json!({"a": 1, "b": 2})), &cart("shop.Cart", json!({"b": 2, "a": 1})), &exact());
    let d = assert_differ(&cart("shop.Cart", json!({"a": 1})), &cart("shop.Order", json!({"a": 1})), &exact());
    assert!(d.expected.contains("shop.Cart") && d.got.contains("shop.Order"), "{d:?}");
    assert_differ(&cart("a.Cart", json!({"a": 1})), &cart("b.Cart", json!({"a": 1})), &exact());
    let d = assert_differ(&cart("shop.Cart", json!({"a": 1, "b": 2})), &cart("shop.Cart", json!({"a": 1})), &exact());
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$.b", "2", "(missing)"));
    let d = assert_differ(
        &cart("shop.Cart", json!({"a": {"x": [1, 2]}})),
        &cart("shop.Cart", json!({"a": {"x": [1, 3]}})),
        &exact(),
    );
    assert_eq!(d.path, "$.a.x[1]");
    assert_differ(&cart("shop.Cart", json!({"a": 1})), &json!({"a": 1}), &exact());
}

#[test]
fn an_object_does_not_care_about_field_order_but_a_dict_field_keeps_its_own() {
    let obj = |fields: Value| json!({"$t": "object", "class": "m.C", "fields": fields});
    let a = obj(json!({"x": dict(json!([["b", 1], ["a", 2]]))}));
    let b = obj(json!({"x": dict(json!([["a", 2], ["b", 1]]))}));
    assert_differ(&a, &b, &exact());
    assert_same(&a, &b, &any_order());
}

// ------------------------------------------------------------------------- bytes and arrays

fn bytes_value(data: &[u8], class: Option<&str>) -> Value {
    let mut v = json!({"$t": "bytes", "b64": b64::encode(data)});
    if let Some(class) = class {
        v["class"] = json!(class);
    }
    v
}

fn array_value(dtype: &str, shape: Value, data: &[u8]) -> Value {
    json!({"$t": "ndarray", "dtype": dtype, "shape": shape, "b64": b64::encode(data)})
}

fn f64_bytes(values: &[f64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[test]
fn bytes_need_the_same_bytes_and_the_same_class() {
    assert_same(&bytes_value(b"abc", None), &bytes_value(b"abc", None), &exact());
    let d = assert_differ(&bytes_value(b"abc", None), &bytes_value(b"abd", None), &exact());
    assert_eq!((d.expected.as_str(), d.got.as_str()), ("3 bytes, byte 2 is 0x63", "3 bytes, byte 2 is 0x64"));
    let d = assert_differ(&bytes_value(b"abc", None), &bytes_value(b"abcd", None), &exact());
    assert_eq!((d.expected.as_str(), d.got.as_str()), ("3 bytes", "4 bytes"));
    assert_differ(&bytes_value(b"abc", None), &bytes_value(b"abc", Some("bytearray")), &exact());
    assert_same(&bytes_value(b"abc", Some("Buffer")), &bytes_value(b"abc", Some("Buffer")), &exact());
    // the same bytes written without padding are the same bytes
    assert_same(&bytes_value(b"hello", None), &json!({"$t": "bytes", "b64": "aGVsbG8"}), &exact());
    assert_same(&bytes_value(b"", None), &bytes_value(b"", None), &exact());
    assert_differ(&bytes_value(b"", None), &bytes_value(b"\0", None), &exact());
}

#[test]
fn an_array_needs_the_same_type_shape_and_bytes() {
    let a = array_value("float64", json!([2]), &f64_bytes(&[1.0, 2.0]));
    assert_same(&a, &array_value("float64", json!([2]), &f64_bytes(&[1.0, 2.0])), &exact());
    assert_differ(&a, &array_value("float32", json!([2]), &f64_bytes(&[1.0, 2.0])), &exact());
    assert_differ(&a, &array_value("float64", json!([1, 2]), &f64_bytes(&[1.0, 2.0])), &exact());
    let d = assert_differ(&a, &array_value("float64", json!([2]), &f64_bytes(&[1.0, 2.5])), &exact());
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$[1]", "2", "2.5"));
    let mut scalar = a.clone();
    scalar["scalar"] = json!(true);
    assert_differ(&a, &scalar, &exact());
    let ints = array_value("int16", json!([2]), &[1, 0, 0xff, 0xff]);
    let other = array_value("int16", json!([2]), &[1, 0, 0xfe, 0xff]);
    let d = assert_differ(&ints, &other, &exact());
    assert_eq!((d.expected.as_str(), d.got.as_str()), ("-1", "-2"));
    let odd = array_value(">f8", json!([1]), &[0; 8]);
    let odd2 = array_value(">f8", json!([1]), &[0, 0, 0, 0, 0, 0, 0, 1]);
    assert_differ(&odd, &odd2, &within(1e-3));
}

#[test]
fn an_array_with_a_tolerance_is_read_element_by_element() {
    let a = array_value("float64", json!([2, 2]), &f64_bytes(&[1.0, 2.0, 3.0, 4.0]));
    let b = array_value("float64", json!([2, 2]), &f64_bytes(&[1.0, 2.0, 3.0, 4.0 + 1e-12]));
    assert_differ(&a, &b, &exact());
    assert_same(&a, &b, &within(1e-9));
    let c = array_value("float64", json!([2, 2]), &f64_bytes(&[1.0, 2.0, 3.5, 4.0]));
    let d = assert_differ(&a, &c, &within(1e-9));
    assert_eq!((d.path.as_str(), d.expected.as_str(), d.got.as_str()), ("$[1][0]", "3", "3.5"));
    let f32a = array_value("float32", json!([2]), &f32_bytes(&[1.0, 2.0]));
    let f32b = array_value("float32", json!([2]), &f32_bytes(&[1.0, 2.000_000_2]));
    assert_differ(&f32a, &f32b, &exact());
    assert_same(&f32a, &f32b, &within(1e-6));
    let nan = array_value("float64", json!([1]), &f64_bytes(&[f64::NAN]));
    assert_same(&nan, &nan.clone(), &within(1e-9));
}

#[test]
fn dates_decimals_and_undefined_compare_by_tag_and_text() {
    for tag in ["date", "datetime", "time", "timedelta", "decimal"] {
        let v = |text: &str| json!({"$t": tag, "v": text});
        assert_same(&v("1"), &v("1"), &exact());
        assert_differ(&v("1"), &v("2"), &exact());
    }
    let dec = |t: &str| json!({"$t": "decimal", "v": t});
    assert_differ(&dec("1.0"), &dec("1.00"), &exact());
    assert_differ(&json!({"$t": "date", "v": "2024-01-01"}), &json!({"$t": "datetime", "v": "2024-01-01"}), &exact());
    assert_differ(&json!({"$t": "decimal", "v": "1"}), &json!(1), &exact());
    assert_same(&json!({"$t": "undefined"}), &json!({"$t": "undefined"}), &exact());
    assert_differ(&json!({"$t": "undefined"}), &json!(null), &exact());
    assert_differ(&json!([{"$t": "undefined"}]), &json!([null]), &exact());
}

#[test]
fn an_unknown_tag_is_compared_field_by_field() {
    let a = json!({"$t": "future", "x": 1, "y": [1, 2]});
    assert_same(&a, &json!({"y": [1, 2], "$t": "future", "x": 1}), &exact());
    assert_differ(&a, &json!({"$t": "future", "x": 1, "y": [1, 3]}), &exact());
    assert_differ(&a, &json!({"$t": "other", "x": 1, "y": [1, 2]}), &exact());
}

#[test]
fn a_value_that_is_not_data_is_never_comparable() {
    let sock = json!({"$t": "opaque", "class": "socket.socket", "repr": "<socket>"});
    let d = assert_differ(&sock, &sock.clone(), &exact());
    assert!(d.expected.contains("cannot be compared") && d.got.contains("cannot be compared"), "{d:?}");
    let d = assert_differ(&json!([1, sock.clone()]), &json!([1, 2]), &exact());
    assert_eq!(d.path, "$[1]");
    assert!(d.expected.contains("not data"));
    assert_differ(&json!(1), &sock, &exact());
}

// ------------------------------------------------------------------------------- shared / ref

#[test]
fn shared_values_are_compared_as_graphs() {
    let x = json!({"n": 1});
    let a = json!([shared(1, x.clone()), reference(1)]);
    assert_same(&a, &a.clone(), &exact());
    // the ids are only names: the graph is what counts
    let renamed = json!([shared(7, x.clone()), reference(7)]);
    assert_same(&a, &renamed, &exact());
    // shared on one side and copied on the other
    let copied = json!([x.clone(), x.clone()]);
    let d = assert_differ(&a, &copied, &exact());
    assert_eq!(d.path, "$[0]");
    assert!(d.expected.contains("more than one place") && d.got.contains("separate copy"), "{d:?}");
    assert_differ(&copied, &a, &exact());
    let half = json!([shared(1, x.clone()), x.clone()]);
    let d = assert_differ(&a, &half, &exact());
    assert_eq!(d.path, "$[1]");
    // a shared value with other contents
    assert_differ(&a, &json!([shared(1, json!({"n": 2})), reference(1)]), &exact());
}

#[test]
fn a_ref_must_point_at_the_value_the_other_side_points_at() {
    let one = json!({"a": 1});
    let two = json!({"a": 2});
    let a = json!([shared(1, one.clone()), shared(2, two.clone()), reference(1), reference(2)]);
    let crossed = json!([shared(1, one.clone()), shared(2, two.clone()), reference(2), reference(1)]);
    assert_same(&a, &a.clone(), &exact());
    let d = assert_differ(&a, &crossed, &exact());
    assert_eq!(d.path, "$[2]");
    assert!(d.expected.contains("$[0]") && d.got.contains("$[1]"), "{d:?}");
    // equal contents do not make two values the same object
    let twins = json!([shared(1, one.clone()), shared(2, one.clone()), reference(1), reference(2)]);
    let swapped = json!([shared(1, one.clone()), shared(2, one.clone()), reference(2), reference(1)]);
    assert_differ(&twins, &swapped, &exact());
}

#[test]
fn map_keys_keep_their_relationship_to_objects_elsewhere_in_the_result() {
    let graph = |a, b, x, y| {
        json!([
            shared(a, json!({"id":1})), shared(b, json!({"id":2})),
            {"$t":"map", "v":[[reference(x),"first"],[reference(y),"second"]]}
        ])
    };
    let original = graph(1, 2, 1, 2);
    let crossed = graph(1, 2, 2, 1);
    assert_differ(&original, &crossed, &exact());
    assert_same(&original, &graph(7, 8, 7, 8), &exact());
    // A key can also be the first appearance of a shared value.
    let keys = |x, y| {
        json!([
            {"$t":"map","v":[[shared(1,json!({})),1],[shared(2,json!({})),2]]},
            reference(x), reference(y)
        ])
    };
    assert_differ(&keys(1, 2), &keys(2, 1), &exact());
    // Tolerance and order rules for values must never relax key equality.
    let map = |key| json!({"$t":"map","v":[[key,0]]});
    let rules = Rules { unordered: true, float_tolerance: 0.1, ..exact() };
    assert_differ(&map(json!(10.0)), &map(json!(10.1)), &rules);
    assert_differ(&map(json!([1, 2])), &map(json!([2, 1])), &rules);
}

#[test]
fn unordered_tolerance_does_not_skip_aliases_or_opaque_items() {
    let r = Rules { unordered: true, float_tolerance: 1e-6, ..exact() };
    let ref_counts =
        |id| json!([shared(1, json!({"n":1})), shared(2, json!({"n":2})), reference(1), reference(id), reference(2)]);
    assert_differ(&ref_counts(1), &ref_counts(2), &r);
    assert_same(&ref_counts(1), &ref_counts(1), &r);
    let opaque = json!([{"$t":"opaque", "class":"socket"}]);
    assert_differ(&opaque, &opaque, &r);
    let rows = |a, b, n| {
        json!([
            shared(1, json!({"id":1})),shared(2, json!({"id":2})),
            {"left":reference(a),"right":reference(b),"score":n}
        ])
    };
    assert_differ(&rows(1, 2, 1.0), &rows(2, 1, 1.0), &r);
    assert_same(&rows(1, 2, 1.0), &rows(1, 2, 1.0000001), &r);
}

#[test]
fn a_cycle_ends_the_comparison() {
    let node = |next: Value| json!({"n": 1, "next": next});
    let cyclic = shared(1, node(reference(1)));
    assert_same(&cyclic, &cyclic.clone(), &exact());
    assert_same(&cyclic, &shared(4, node(reference(4))), &exact());
    // the same contents, unrolled once, are another shape
    let unrolled = shared(1, node(json!({"n": 1, "next": null})));
    assert_differ(&cyclic, &unrolled, &exact());
    assert_differ(&unrolled, &cyclic, &exact());
    // two nodes pointing at each other
    let ring = shared(1, json!({"id": "a", "peer": shared(2, json!({"id": "b", "peer": reference(1)}))}));
    assert_same(&ring, &ring.clone(), &exact());
    let wrong = shared(1, json!({"id": "a", "peer": shared(2, json!({"id": "b", "peer": reference(2)}))}));
    assert_differ(&ring, &wrong, &exact());
    assert_same(&ring, &ring.clone(), &any_order());
    assert_same(&ring, &ring.clone(), &within(1e-9));
}

#[test]
fn sharing_inside_a_bag_is_still_read_as_sharing() {
    let r = any_order();
    let a = json!([shared(1, json!({"k": 1})), json!(5), reference(1)]);
    let b = json!([json!(5), shared(1, json!({"k": 1})), reference(1)]);
    assert_same(&a, &b, &r);
}

// -------------------------------------------------------------------------------------- ignore

#[test]
fn ignored_paths_are_skipped_on_both_sides_present_or_not() {
    let rules = ignoring(&["$.created_at"]);
    let a = json!({"id": 1, "created_at": "2024-01-01"});
    let b = json!({"id": 1, "created_at": "2025-06-06"});
    let c = json!({"id": 1});
    assert_differ(&a, &b, &exact());
    assert_same(&a, &b, &rules);
    assert_same(&a, &c, &rules);
    assert_same(&c, &a, &rules);
    assert_differ(&json!({"id": 1, "x": 1}), &c, &rules);
    assert_differ(&json!({"id": 2, "created_at": "a"}), &json!({"id": 1, "created_at": "a"}), &rules);
}

#[test]
fn ignore_paths_know_indexes_wildcards_and_nested_names() {
    let rows = |n: i64, ts: &str| json!({"items": [{"id": n, "meta": {"ts": ts, "who": "x"}}, {"id": n + 1, "meta": {"ts": ts, "who": "y"}}]});
    let rules = ignoring(&["$.items[*].id", "$.items[*].meta.ts"]);
    assert_same(&rows(1, "a"), &rows(7, "b"), &rules);
    let mut changed = rows(1, "a");
    changed["items"][1]["meta"]["who"] = json!("z");
    assert_eq!(assert_differ(&rows(1, "a"), &changed, &rules).path, "$.items[1].meta.who");

    let first_only = ignoring(&["$.items[0].id"]);
    assert_differ(&rows(1, "a"), &rows(7, "a"), &first_only);
    let a = json!({"items": [{"id": 1}, {"id": 2}]});
    let b = json!({"items": [{"id": 9}, {"id": 2}]});
    assert_same(&a, &b, &first_only);
    assert_differ(&a, &json!({"items": [{"id": 1}, {"id": 9}]}), &first_only);

    let roots = ignoring(&["$[*].id"]);
    assert_same(&json!([{"id": 1, "v": 2}, {"id": 5, "v": 3}]), &json!([{"id": 8, "v": 2}, {"id": 9, "v": 3}]), &roots);
    assert_differ(&json!([{"id": 1, "v": 2}]), &json!([{"id": 1, "v": 3}]), &roots);

    let any_key = ignoring(&["$.meta.*"]);
    assert_same(&json!({"meta": {"a": 1, "b": 2}, "k": 1}), &json!({"meta": {"c": 3}, "k": 1}), &any_key);
    assert_differ(&json!({"meta": {"a": 1}, "k": 1}), &json!({"meta": {"a": 1}, "k": 2}), &any_key);
    // an index pattern does not match a key, and a key pattern does not match an index
    assert_differ(&json!({"a": 1}), &json!({"a": 2}), &ignoring(&["$[0]"]));
    assert_differ(&json!([1]), &json!([2]), &ignoring(&["$.a"]));
}

#[test]
fn ignored_items_of_a_list_leave_the_rest_in_order() {
    let rules = ignoring(&["$[1]"]);
    assert_same(&json!([1, "x", 3]), &json!([1, "y", 3]), &rules);
    // the second item is skipped on each side, so what is left is [1, 3] against [1]
    assert_differ(&json!([1, "x", 3]), &json!([1, 3]), &rules);
    assert_same(&json!([1, "x", 3]), &json!([1, "y", 3]), &rules);
    assert_differ(&json!([1, "x", 3]), &json!([2, "x", 3]), &rules);
    let all = ignoring(&["$[*]"]);
    assert_same(&json!([1, 2, 3]), &json!([4]), &all);
}

#[test]
fn ignore_paths_work_in_bags_objects_and_with_odd_spellings() {
    let both = Rules { unordered: true, ignore: vec!["$[*].id".into()], ..Rules::default() };
    assert_same(
        &json!([{"id": 1, "n": "a"}, {"id": 2, "n": "b"}]),
        &json!([{"id": 9, "n": "b"}, {"id": 8, "n": "a"}]),
        &both,
    );
    assert_differ(
        &json!([{"id": 1, "n": "a"}, {"id": 2, "n": "b"}]),
        &json!([{"id": 9, "n": "b"}, {"id": 8, "n": "z"}]),
        &both,
    );
    let obj = |fields: Value| json!({"$t": "object", "class": "m.C", "fields": fields});
    assert_same(&obj(json!({"a": 1, "ts": 5})), &obj(json!({"a": 1, "ts": 6})), &ignoring(&["$.ts"]));
    // without the dollar, with quotes, and the whole value
    assert_same(&json!({"a": 1, "ts": 5}), &json!({"a": 1, "ts": 6}), &ignoring(&["ts"]));
    assert_same(&json!({"a b": 1}), &json!({"a b": 2}), &ignoring(&["$[\"a b\"]"]));
    assert_same(&json!(1), &json!(2), &ignoring(&["$"]));
    // a path that is not a path ignores nothing
    assert_differ(&json!({"a": 1}), &json!({"a": 2}), &ignoring(&["$..a", "$[x]", "$.a["]));
    let tolerant = Rules { float_tolerance: 1e-6, unordered: true, ignore: vec!["$[*].id".into()], ..Rules::default() };
    assert_same(
        &json!([{"id": 1, "v": 1.0}, {"id": 2, "v": 2.0}]),
        &json!([{"id": 5, "v": 2.000_000_000_1}, {"id": 6, "v": 1.0}]),
        &tolerant,
    );
}

#[test]
fn a_difference_never_shows_more_than_240_characters() {
    let long: String = "x".repeat(5000);
    let d = assert_differ(&json!({"a": [long.clone()]}), &json!({"a": [long.clone() + "y"]}), &exact());
    assert!(d.expected.chars().count() <= 240 && d.got.chars().count() <= 240);
    assert_eq!(d.path, "$.a[0]");
    let many: Vec<Value> = (0..1000).map(|i| json!(i)).collect();
    let d = assert_differ(&Value::Array(many.clone()), &Value::Array(many[..999].to_vec()), &exact());
    assert!(d.expected.chars().count() <= 240 && d.got.chars().count() <= 240, "{d:?}");
}

// --------------------------------------------------------------------------------- answers

fn returned(v: Value) -> Answer {
    Answer { result: Some(v), ..Answer::default() }
}

fn raised(class: &str, message: &str) -> Answer {
    Answer {
        raised: Some(Raised { type_name: class.into(), message: message.into(), detail: None }),
        ..Answer::default()
    }
}

fn must(found: Option<Mismatch>) -> Mismatch {
    found.unwrap_or_else(|| panic!("the answers should differ"))
}

#[test]
fn an_answer_is_made_from_a_harness_reply() {
    let reply: HarnessReply = serde_json::from_str(
        r#"{"ok":true,"result":[1,2],"args_after":[[3]],"dur_s":0.5,"effects_ok":false,"refused":["sql SELECT 1"],"effects_unused":[2]}"#,
    )
    .unwrap_or_default();
    let a = Answer::from_reply(&reply);
    assert_eq!(a.result, Some(json!([1, 2])));
    assert_eq!(a.args_after, Some(vec![json!([3])]));
    assert_eq!(
        (a.effects_ok, a.refused.clone(), a.effects_unused.clone(), a.dur_s),
        (false, vec!["sql SELECT 1".to_string()], vec![2], Some(0.5))
    );
    assert!(a.failure.is_none());
    // a reply with no word on effects is a clean one
    assert!(Answer::from_reply(&HarnessReply { ok: true, ..HarnessReply::default() }).effects_ok);
    let refused = Answer::from_reply(&HarnessReply {
        ok: false,
        error: Some("no such function".into()),
        ..HarnessReply::default()
    });
    assert_eq!(refused.failure, Some(CallFailure::Error("no such function".into())));
    let nameless = Answer::from_reply(&HarnessReply::default());
    assert!(matches!(nameless.failure, Some(CallFailure::Error(ref t)) if !t.is_empty()));
    assert_eq!(Answer::timeout().failure, Some(CallFailure::Timeout));
    assert_eq!(Answer::crash("boom").failure, Some(CallFailure::Crash("boom".into())));
    let raised_reply: HarnessReply =
        serde_json::from_str(r#"{"ok":true,"raised":{"type":"ValueError","message":"no"}}"#).unwrap_or_default();
    assert_eq!(Answer::from_reply(&raised_reply).raised.map(|r| r.type_name), Some("ValueError".to_string()));
}

#[test]
fn how_an_answer_comes_and_what_an_error_carries_are_part_of_it() {
    let promise = Answer { traits: vec!["promise".into()], ..returned(json!(1)) };
    assert_eq!(must(compare(&promise, &returned(json!(1)), &exact())).path, "$ form");
    assert_same_answer(&promise, &promise.clone());

    let coded = |code: &str| {
        let mut a = raised("Error", "no");
        a.raised.as_mut().unwrap().detail = Some(json!({"code": code}));
        a
    };
    let spoken = Rules { exception_message: true, ..exact() };
    assert_eq!(must(compare(&coded("E1"), &coded("E2"), &spoken)).kind, FailureKind::Exception);
    assert!(compare(&coded("E1"), &raised("Error", "no"), &spoken).is_some());
    assert_eq!(compare(&coded("E1"), &coded("E2"), &Rules { exception_message: false, ..exact() }), None);
}

fn assert_same_answer(a: &Answer, b: &Answer) {
    assert_eq!(compare(a, b, &exact()), None);
}

#[test]
fn a_set_that_keeps_its_order_is_compared_in_order() {
    let set = |v: Value| returned(json!({"$t": "set", "v": v}));
    let (a, b) = (set(json!([1, 2])), set(json!([2, 1])));
    assert_eq!(compare(&a, &b, &exact()), None, "a Python set has no order");
    let ordered = Rules { ordered_sets: true, ..exact() };
    assert!(compare(&a, &b, &ordered).is_some());
    assert_eq!(compare(&a, &b, &Rules { unordered: true, ..ordered }), None);
}

#[test]
fn answers_can_be_stored_and_read_back() {
    let a = Answer {
        result: Some(json!({"a": [1, 2.5]})),
        args_after: Some(vec![json!([1])]),
        refused: vec!["http GET x".into()],
        effects_ok: false,
        dur_s: Some(0.25),
        ..Answer::default()
    };
    let text = serde_json::to_string(&a).unwrap_or_default();
    assert_eq!(serde_json::from_str::<Answer>(&text).ok(), Some(a));
    let crash = Answer::crash("tail");
    let text = serde_json::to_string(&crash).unwrap_or_default();
    assert_eq!(serde_json::from_str::<Answer>(&text).ok(), Some(crash));
    let bare: Answer = serde_json::from_str("{}").unwrap_or_default();
    assert!(bare.effects_ok, "an answer that says nothing about effects had no trouble with them");
}

#[test]
fn equal_answers_have_no_mismatch() {
    let r = exact();
    assert_eq!(compare(&returned(json!([1, 2])), &returned(json!([1, 2])), &r), None);
    assert_eq!(compare(&raised("ValueError", "a"), &raised("ValueError", "b"), &r), None);
    assert_eq!(compare(&Answer::timeout(), &Answer::timeout(), &r), None);
    assert_eq!(compare(&Answer::crash("a"), &Answer::crash("b"), &r), None, "dying alike is alike");
    assert_eq!(compare(&Answer::default(), &returned(json!(null)), &r), None, "a null result and none are the same");
}

#[test]
fn a_candidate_that_fails_where_the_original_answered_is_a_timeout_or_a_crash() {
    let r = exact();
    let m = must(compare(&returned(json!(1)), &Answer::timeout(), &r));
    assert_eq!(m.kind, FailureKind::Timeout);
    let m = must(compare(&returned(json!(1)), &Answer::crash("segfault"), &r));
    assert_eq!(m.kind, FailureKind::Crash);
    assert!(m.got.contains("segfault") && m.expected.contains("returned 1"), "{m:?}");
    let error = Answer { failure: Some(CallFailure::Error("cannot import".into())), ..Answer::default() };
    let m = must(compare(&raised("ValueError", "x"), &error, &r));
    assert_eq!(m.kind, FailureKind::Crash);
    assert!(m.got.contains("cannot import"));
    // a timeout where the original crashed is still a difference, and a crash where it timed out
    assert_eq!(compare(&Answer::crash("x"), &Answer::timeout(), &r).map(|m| m.kind), Some(FailureKind::Timeout));
    assert_eq!(compare(&Answer::timeout(), &Answer::crash("x"), &r).map(|m| m.kind), Some(FailureKind::Crash));
    // a failure beats a different value in the order of the checks
    let both = Answer { failure: Some(CallFailure::Timeout), result: Some(json!(9)), ..Answer::default() };
    assert_eq!(compare(&returned(json!(1)), &both, &r).map(|m| m.kind), Some(FailureKind::Timeout));
}

#[test]
fn a_candidate_that_answers_where_the_original_failed_is_a_difference() {
    let m = must(compare(&Answer::timeout(), &returned(json!(1)), &exact()));
    assert_eq!(m.kind, FailureKind::Result, "the candidate did not time out: it answered");
    assert!(m.expected.contains("did not answer") && m.got.contains("returned 1"), "{m:?}");
}

#[test]
fn raising_and_returning_are_different_answers() {
    let r = exact();
    let m = must(compare(&returned(json!(1)), &raised("ValueError", "bad"), &r));
    assert_eq!(m.kind, FailureKind::Exception);
    assert_eq!((m.expected.as_str(), m.got.as_str()), ("returned 1", "raised ValueError: bad"));
    let m = must(compare(&raised("ValueError", "bad"), &returned(json!(1)), &r));
    assert_eq!(m.kind, FailureKind::Exception);
    assert_eq!(
        compare(&raised("ValueError", "a"), &raised("KeyError", "a"), &r).map(|m| m.kind),
        Some(FailureKind::Exception)
    );
    assert_eq!(compare(&raised("a.Err", "a"), &raised("b.Err", "a"), &r).map(|m| m.kind), Some(FailureKind::Exception));
}

#[test]
fn the_exception_message_counts_only_when_the_rules_ask() {
    let strict = Rules { exception_message: true, ..Rules::default() };
    let m = must(compare(&raised("ValueError", "a"), &raised("ValueError", "b"), &strict));
    assert_eq!(m.kind, FailureKind::Exception);
    assert_eq!((m.expected.as_str(), m.got.as_str()), ("raised ValueError: a", "raised ValueError: b"));
    assert_eq!(compare(&raised("ValueError", "a"), &raised("ValueError", "a"), &strict), None);
    assert_eq!(compare(&raised("ValueError", ""), &raised("ValueError", ""), &strict), None);
}

#[test]
fn a_different_value_is_a_result_mismatch_with_its_path() {
    let m = must(compare(&returned(json!({"a": [1, 2]})), &returned(json!({"a": [1, 3]})), &exact()));
    assert_eq!(
        (m.kind, m.path.as_str(), m.expected.as_str(), m.got.as_str()),
        (FailureKind::Result, "$.a[1]", "2", "3")
    );
    let rules = ignoring(&["$.a[*]"]);
    assert_eq!(compare(&returned(json!({"a": [1, 2]})), &returned(json!({"a": [1, 3]})), &rules), None);
    // an exception is judged on its type: the values underneath are not looked at
    let both_raise = Answer { result: Some(json!(1)), ..raised("E", "") };
    assert_eq!(compare(&both_raise, &raised("E", ""), &exact()), None);
}

#[test]
fn what_a_call_does_to_its_arguments_is_compared_and_absent_means_unchanged() {
    let r = exact();
    let changed =
        |args: Value| Answer { result: Some(json!(1)), args_after: args.as_array().cloned(), ..Answer::default() };
    assert_eq!(compare(&changed(json!([[1, 2]])), &changed(json!([[1, 2]])), &r), None);
    let m = must(compare(&changed(json!([[1, 2], {"k": 1}])), &changed(json!([[1, 2], {"k": 2}])), &r));
    assert_eq!(
        (m.kind, m.path.as_str(), m.expected.as_str(), m.got.as_str()),
        (FailureKind::Mutation, "args[1].k", "1", "2")
    );
    let m = must(compare(&changed(json!([[1, 2]])), &returned(json!(1)), &r));
    assert_eq!(m.kind, FailureKind::Mutation);
    assert!(m.got.contains("left as they were"), "{m:?}");
    let m = must(compare(&returned(json!(1)), &changed(json!([[1, 2]])), &r));
    assert_eq!(m.kind, FailureKind::Mutation);
    assert!(m.expected.contains("left as they were"), "{m:?}");
    assert_eq!(
        compare(&changed(json!([[1], [2]])), &changed(json!([[1]])), &r).map(|m| m.kind),
        Some(FailureKind::Mutation)
    );
    // the ignore paths apply to each argument
    let rules = ignoring(&["$.stamp"]);
    assert_eq!(compare(&changed(json!([{"stamp": 1, "x": 1}])), &changed(json!([{"stamp": 2, "x": 1}])), &rules), None);
}

#[test]
fn what_a_call_does_to_its_receiver_is_compared() {
    let r = exact();
    let with = |v: Value| Answer { result: Some(json!(0)), this_after: Some(v), ..Answer::default() };
    assert_eq!(compare(&with(json!({"n": 1})), &with(json!({"n": 1})), &r), None);
    let m = must(compare(&with(json!({"n": 1})), &with(json!({"n": 2})), &r));
    assert_eq!((m.kind, m.path.as_str()), (FailureKind::Mutation, "this.n"));
    assert_eq!(compare(&with(json!({"n": 1})), &returned(json!(0)), &r).map(|m| m.path), Some("this".to_string()));
    assert_eq!(compare(&returned(json!(0)), &with(json!({"n": 1})), &r).map(|m| m.kind), Some(FailureKind::Mutation));
}

#[test]
fn a_value_comes_before_a_mutation_in_the_order_of_checks() {
    let a = Answer { result: Some(json!(1)), args_after: Some(vec![json!(1)]), ..Answer::default() };
    let b = Answer { result: Some(json!(2)), args_after: Some(vec![json!(2)]), ..Answer::default() };
    assert_eq!(compare(&a, &b, &exact()).map(|m| m.kind), Some(FailureKind::Result));
    let c = Answer { result: Some(json!(1)), args_after: Some(vec![json!(2)]), ..Answer::default() };
    assert_eq!(compare(&a, &c, &exact()).map(|m| m.kind), Some(FailureKind::Mutation));
}

#[test]
fn reaching_outside_is_a_difference_only_when_the_original_did_not() {
    let r = exact();
    let reached = Answer {
        result: Some(json!(1)),
        effects_ok: false,
        refused: vec!["sql SELECT name FROM users".into(), "http GET https://x.test".into()],
        ..Answer::default()
    };
    let m = must(compare(&returned(json!(1)), &reached, &r));
    assert_eq!(m.kind, FailureKind::Effects);
    assert_eq!(m.got, "sql SELECT name FROM users; http GET https://x.test");
    let bare = Answer { effects_ok: false, ..returned(json!(1)) };
    assert!(compare(&returned(json!(1)), &bare, &r).is_some_and(|m| m.got.contains("outside")));
    assert_eq!(compare(&reached, &reached.clone(), &r), None, "the original reached outside too: same trouble");
    assert_eq!(compare(&reached, &returned(json!(1)), &r), None, "the candidate no longer reaches: fine");
    // a wrong value is reported before the outside
    let wrong = Answer { result: Some(json!(2)), ..reached };
    assert_eq!(compare(&returned(json!(1)), &wrong, &r).map(|m| m.kind), Some(FailureKind::Result));
}

#[test]
fn the_control_asks_whether_the_original_agrees_with_itself() {
    let r = exact();
    assert!(stable(&returned(json!([1, 2])), &returned(json!([1, 2])), &r));
    assert!(!stable(&returned(json!([1, 2])), &returned(json!([2, 1])), &r));
    assert!(stable(&returned(json!([1, 2])), &returned(json!([2, 1])), &any_order()));
    assert!(!stable(&returned(json!(1)), &raised("E", ""), &r));
    assert!(!stable(&returned(json!(1)), &Answer::timeout(), &r));
    assert!(stable(&Answer::timeout(), &Answer::timeout(), &r));
    let leaky = Answer { effects_ok: false, ..returned(json!(1)) };
    assert!(!stable(&leaky, &returned(json!(1)), &r), "reaching outside once and not the other time is not stable");
    assert!(!stable(&returned(json!({"t": 1})), &returned(json!({"t": 2})), &r));
    assert!(stable(&returned(json!({"t": 1})), &returned(json!({"t": 2})), &ignoring(&["$.t"])));
}

// -------------------------------------------------------------------------------- properties

fn random_value(rng: &mut fastrand::Rng, depth: usize) -> Value {
    let top = if depth >= 3 { 9 } else { 18 };
    match rng.usize(0..top) {
        0 => json!(null),
        1 => json!(rng.bool()),
        2 => json!(rng.i64(-1000..1000)),
        3 => json!(rng.f64() * 100.0 - 50.0),
        4 => json!((0..rng.usize(0..6)).map(|_| rng.alphanumeric()).collect::<String>()),
        5 => tagged_float(["NaN", "Infinity", "-Infinity", "-0.0"][rng.usize(0..4)]),
        6 => big(&format!("{}{}", rng.u64(1..u64::MAX), rng.u64(0..u64::MAX))),
        7 => json!({"$t": "date", "v": "2024-02-29"}),
        8 => bytes_value(&(0..rng.usize(0..8)).map(|_| rng.u8(..)).collect::<Vec<u8>>(), None),
        9 | 10 => Value::Array((0..rng.usize(0..5)).map(|_| random_value(rng, depth + 1)).collect()),
        11 => tuple(Value::Array((0..rng.usize(0..4)).map(|_| random_value(rng, depth + 1)).collect())),
        12 => set(Value::Array((0..rng.usize(0..4)).map(|_| random_value(rng, depth + 1)).collect())),
        13 | 14 => {
            let mut map = Map::new();
            for _ in 0..rng.usize(0..4) {
                map.insert(format!("k{}", rng.u8(..)), random_value(rng, depth + 1));
            }
            Value::Object(map)
        }
        15 => dict(Value::Array(
            (0..rng.usize(1..4)).map(|i| json!([format!("z{}", 9 - i), random_value(rng, depth + 1)])).collect(),
        )),
        16 => {
            json!({"$t": "object", "class": "m.C", "fields": {"a": random_value(rng, depth + 1), "b": random_value(rng, depth + 1)}})
        }
        _ => json!({"$t": "map", "v": [[random_value(rng, 3), random_value(rng, depth + 1)]]}),
    }
}

#[test]
fn any_value_equals_itself_under_every_set_of_rules() {
    let mut rng = fastrand::Rng::with_seed(7);
    let rule_sets =
        [exact(), any_order(), within(1e-9), Rules { unordered: true, float_tolerance: 1e-6, ..Rules::default() }];
    for _ in 0..400 {
        let v = random_value(&mut rng, 0);
        for rules in &rule_sets {
            assert_eq!(diff(&v, &v.clone(), rules), None, "{v} under {rules:?}");
        }
    }
}

#[test]
fn unordered_accepts_every_permutation_and_rejects_a_changed_element() {
    let mut rng = fastrand::Rng::with_seed(11);
    let rule_sets = [any_order(), Rules { unordered: true, float_tolerance: 1e-6, ..Rules::default() }];
    for round in 0..200 {
        let items: Vec<Value> = (0..rng.usize(1..9)).map(|_| random_value(&mut rng, 1)).collect();
        let original = Value::Array(items.clone());
        let mut shuffled = items.clone();
        rng.shuffle(&mut shuffled);
        let mut changed = items.clone();
        let at = rng.usize(0..changed.len());
        changed[at] = json!(format!("changed-{round}"));
        rng.shuffle(&mut changed);
        for rules in &rule_sets {
            assert_eq!(diff(&original, &Value::Array(shuffled.clone()), rules), None, "{original} vs {shuffled:?}");
            assert!(diff(&original, &Value::Array(changed.clone()), rules).is_some(), "{original} vs {changed:?}");
        }
    }
}

#[test]
fn a_big_unordered_list_is_fast_to_compare() {
    let a: Vec<Value> = (0..50_000).map(|i| json!({"id": i, "name": format!("n{i}")})).collect();
    let mut b = a.clone();
    b.reverse();
    let start = std::time::Instant::now();
    assert_same(&Value::Array(a), &Value::Array(b), &any_order());
    assert!(start.elapsed().as_secs() < 20, "took {:?}", start.elapsed());
}

#[test]
fn nothing_panics_on_malformed_tagged_values() {
    let odd = [
        json!({"$t": "tuple"}),
        json!({"$t": "tuple", "v": 3}),
        json!({"$t": "set", "v": "x"}),
        json!({"$t": "dict", "v": [1, 2]}),
        json!({"$t": "dict", "v": [["a"]]}),
        json!({"$t": "map", "v": "no"}),
        json!({"$t": "object"}),
        json!({"$t": "object", "class": 5, "fields": []}),
        json!({"$t": "ndarray"}),
        json!({"$t": "ndarray", "dtype": "float64", "shape": "x", "b64": "!!!"}),
        json!({"$t": "bytes", "b64": 5}),
        json!({"$t": "int", "v": 5}),
        json!({"$t": "float", "v": "abc"}),
        json!({"$t": "shared"}),
        json!({"$t": "ref", "id": "x"}),
        json!({"$t": 5}),
        json!({"$t": "date"}),
    ];
    for a in &odd {
        for b in &odd {
            for rules in [exact(), any_order(), within(1e-3)] {
                let _ = first_difference(a, b, &rules);
            }
        }
        assert_eq!(first_difference(a, &a.clone(), &exact()), None, "{a}");
    }
}

#[test]
fn very_deep_values_end_with_a_difference_instead_of_a_crash() {
    let mut deep = json!(1);
    for _ in 0..600 {
        deep = json!([deep]);
    }
    let d = first_difference(&deep, &deep.clone(), &exact());
    assert!(d.is_some_and(|d| d.expected.contains("too deeply")));
}

// ----------------------------------------------------------------- bags under a tolerance

#[test]
fn a_big_bag_of_dicts_under_a_tolerance_matches_in_reasonable_time() {
    let n = 2000;
    let make = |scale: f64, reversed: bool| -> Value {
        let mut items: Vec<Value> = (0..n)
            .map(|i| {
                let x = (f64::from(i) + 1.0) * 1.37;
                json!({"a": x * scale, "b": [x * 2.0 * scale, "x"]})
            })
            .collect();
        if reversed {
            items.reverse();
        }
        Value::Array(items)
    };
    let rules = Rules { float_tolerance: 1e-9, unordered: true, ..Rules::default() };
    let start = std::time::Instant::now();
    assert_same(&make(1.0, false), &make(1.0 + 1e-12, true), &rules);
    assert!(start.elapsed() < std::time::Duration::from_secs(20), "took {:?}", start.elapsed());
    // one value moved past the tolerance is found
    let mut moved = make(1.0, true);
    moved[700]["b"][0] = json!(123.5);
    let d = assert_differ(&make(1.0, false), &moved, &rules);
    assert!(d.path.starts_with("$["), "{d:?}");
}

#[test]
fn a_bag_of_clustered_floats_pairs_each_one_with_its_own_partner() {
    let rules = Rules { float_tolerance: 1e-6, unordered: true, ..Rules::default() };
    let base: Vec<Value> = (0..2000).map(|i| json!(1.0 + f64::from(i) * 1e-7)).collect();
    let mut shuffled = base.clone();
    shuffled.reverse();
    let shifted: Vec<Value> = shuffled.iter().map(|v| json!(v.as_f64().unwrap_or_default() * (1.0 + 1e-9))).collect();
    let start = std::time::Instant::now();
    assert_same(&Value::Array(base.clone()), &Value::Array(shifted), &rules);
    assert!(start.elapsed() < std::time::Duration::from_secs(20), "took {:?}", start.elapsed());
    // a chain of near values cannot make two items share one partner
    let a = json!([1.0, 1.0000009, 5.0]);
    let b = json!([1.0000004, 1.0000005, 6.0]);
    assert_differ(&a, &b, &rules);
}

#[test]
fn the_window_for_a_bag_with_a_tolerance_never_loses_a_pair_that_is_the_same() {
    let rules = Rules { float_tolerance: 0.1, unordered: true, ..Rules::default() };
    // values on both sides of zero, huge and tiny, infinities, NaN, an int next to a float
    let a = json!([0.0, -0.0, -10.0, 10.0, 1e300, 1e-300, 5, tagged_float("Infinity"), tagged_float("NaN")]);
    let b = json!([
        tagged_float("NaN"),
        5.4,
        0.0,
        9.6,
        -10.9,
        tagged_float("-0.0"),
        1.05e300,
        1.05e-300,
        tagged_float("Infinity")
    ]);
    assert_same(&a, &b, &rules);
    assert_differ(&json!([0.0]), &json!([1e-300]), &rules);
    assert_differ(&json!([10.0]), &json!([11.5]), &rules);
    assert_differ(&json!([tagged_float("Infinity")]), &json!([1e308]), &rules);
    // the first number of an item sits after other fields, in a nested object, or under an ignored key
    let lead = |id: i64, x: f64| json!({"id": id, "inner": {"x": x}, "tag": "t"});
    let rules = Rules { ignore: vec!["$[*].id".into()], ..rules };
    assert_same(&json!([lead(1, 100.0), lead(2, 200.0)]), &json!([lead(9, 205.0), lead(8, 99.0)]), &rules);
}

// ----------------------------------------------------------------- the rest of the findings

#[test]
fn an_ignore_path_that_cannot_be_read_is_a_bad_config_fault_that_names_it() {
    assert!(ignoring(&["$.a", "$[*].id", ".name", "[0]", "$.items[2].*"]).check_ignore().is_ok());
    let err = ignoring(&["$.fine", "$..oops", "$.x"]).check_ignore().unwrap_err();
    assert_eq!(err.code, "bad-config");
    assert!(err.message.contains("$..oops"), "{}", err.message);
    assert!(err.hint.is_some());
    // a path that starts with a bracket is read, and ignores what it says
    assert_same(&json!([1, 2]), &json!([9, 2]), &ignoring(&["[0]"]));
    assert_differ(&json!([1, 2]), &json!([1, 9]), &ignoring(&["[0]"]));
}

#[test]
fn a_reference_to_a_value_that_is_nowhere_in_the_data_is_not_the_same_as_any_other() {
    let rules = exact();
    assert_differ(&json!([reference(1)]), &json!([reference(7)]), &rules);
    assert_same(&json!([reference(1)]), &json!([reference(1)]), &rules);
    // a real pair is still fine
    let a = json!([shared(1, json!([1])), reference(1)]);
    assert_same(&a, &a.clone(), &rules);
}

#[test]
fn keyword_mutations_are_visible_even_when_return_values_match() {
    let same = returned(json!(2));
    let sorted = Answer { kwargs_after: Some(json!({"rows":[1,2]})), ..same.clone() };
    let other = Answer { kwargs_after: Some(json!({"rows":[2,1]})), ..same.clone() };
    for (a, b) in [(&same, &sorted), (&sorted, &same), (&sorted, &other)] {
        let diff = must(compare(a, b, &exact()));
        assert_eq!(diff.kind, FailureKind::Mutation);
        assert!(diff.path.starts_with("kwargs"));
    }
    assert_eq!(compare(&sorted, &sorted, &exact()), None);
}

#[test]
fn recorded_writes_the_candidate_no_longer_makes_are_found_when_the_referee_says_they_are_writes() {
    let original = Answer { effects_unused: vec![4], ..returned(json!(1)) };
    let candidate = Answer { effects_unused: vec![1, 2, 4], ..returned(json!(1)) };
    assert_eq!(dropped_effects(&original, &candidate), [1, 2], "4 was not used by the original either");
    assert_eq!(compare(&original, &candidate, &exact()), None, "reads may go: compare leaves it to the referee");
    // position 1 is a read, 2 a write
    let m = must(compare_dropped_writes(&original, &candidate, |n| n == 2));
    assert_eq!(m.kind, FailureKind::Effects);
    assert!(m.expected.contains("write number 2") && !m.expected.contains("more"), "{m:?}");
    assert_eq!(compare_dropped_writes(&original, &candidate, |n| n == 9), None);
    let two = must(compare_dropped_writes(&original, &candidate, |_| true));
    assert!(two.expected.contains("number 1 (and 1 more)"), "{two:?}");
    // nothing to judge when a side did not answer
    assert_eq!(compare_dropped_writes(&Answer::timeout(), &candidate, |_| true), None);
    assert_eq!(dropped_effects(&candidate, &original), Vec::<u32>::new());
}
