use serde_json::{Value, json};

use crate::google::json_accumulator::{
    FinalizeResult, GoogleJsonAccumulator, PartialArg, ProcessResult,
};

/// One upstream `partialArgs` entry (`{ jsonPath, stringValue, ... }`) as a
/// [`PartialArg`].
fn partial_arg(arg: Value) -> PartialArg {
    PartialArg {
        json_path: arg["jsonPath"].as_str().unwrap_or_default().to_owned(),
        string_value: arg
            .get("stringValue")
            .and_then(Value::as_str)
            .map(str::to_owned),
        number_value: arg.get("numberValue").and_then(Value::as_f64),
        bool_value: arg.get("boolValue").and_then(Value::as_bool),
        null_value: arg.get("nullValue").map(|_| ()),
        will_continue: arg.get("willContinue").and_then(Value::as_bool),
    }
}

/// `accumulator.processPartialArgs([...])`.
fn process(accumulator: &mut GoogleJsonAccumulator, args: Vec<Value>) -> ProcessResult {
    let args: Vec<PartialArg> = args.into_iter().map(partial_arg).collect();
    accumulator
        .process_partial_args(&args)
        .expect("partial args accumulate")
}

/// The upstream `{ currentJSON, textDelta }` object.
fn process_json(result: &ProcessResult) -> Value {
    json!({ "currentJSON": result.current_json, "textDelta": result.text_delta })
}

/// The upstream `{ finalJSON, closingDelta }` object.
fn finalize_json(result: &FinalizeResult) -> Value {
    json!({ "finalJSON": result.final_json, "closingDelta": result.closing_delta })
}

mod google_json_accumulator {
    use super::*;

    mod flat_paths {
        use super::*;

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should accumulate a simple string arg with willContinue
        #[test]
        fn should_accumulate_a_simple_string_arg_with_will_continue() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![
                    json!({ "jsonPath": "$.location", "stringValue": "Boston", "willContinue": true }),
                ],
            );

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "location": "Boston" },
                    "textDelta": r#"{"location":"Boston"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should continue a string arg across multiple chunks
        #[test]
        fn should_continue_a_string_arg_across_multiple_chunks() {
            let mut accumulator = GoogleJsonAccumulator::new();

            process(
                &mut accumulator,
                vec![
                    json!({ "jsonPath": "$.location", "stringValue": "Boston", "willContinue": true }),
                ],
            );

            let continuation_result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.location", "stringValue": ", MA" })],
            );

            assert_eq!(
                process_json(&continuation_result),
                json!({
                    "currentJSON": { "location": "Boston, MA" },
                    "textDelta": ", MA\"",
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should close a continued string on its final chunk
        #[test]
        fn should_close_a_continued_string_on_its_final_chunk() {
            let mut accumulator = GoogleJsonAccumulator::new();
            process(
                &mut accumulator,
                vec![
                    json!({ "jsonPath": "$.location", "stringValue": "Bos", "willContinue": true }),
                ],
            );

            let final_chunk = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.location", "stringValue": "ton" })],
            );

            assert_eq!(final_chunk.text_delta, "ton\"");
            assert_eq!(accumulator.finalize().closing_delta, "}");
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should accumulate a complete string arg (no willContinue)
        #[test]
        fn should_accumulate_a_complete_string_arg_no_will_continue() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.location", "stringValue": "Boston" })],
            );

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "location": "Boston" },
                    "textDelta": r#"{"location":"Boston""#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should accumulate a number arg
        #[test]
        fn should_accumulate_a_number_arg() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.brightness", "numberValue": 50 })],
            );

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "brightness": 50 },
                    "textDelta": r#"{"brightness":50"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should accumulate a boolean arg
        #[test]
        fn should_accumulate_a_boolean_arg() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.enabled", "boolValue": true })],
            );

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "enabled": true },
                    "textDelta": r#"{"enabled":true"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should accumulate a null arg
        #[test]
        fn should_accumulate_a_null_arg() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.nickname", "nullValue": {} })],
            );

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "nickname": null },
                    "textDelta": r#"{"nickname":null"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should accumulate multiple args with commas between them
        #[test]
        fn should_accumulate_multiple_args_with_commas_between_them() {
            let mut accumulator = GoogleJsonAccumulator::new();

            let first_result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.brightness", "numberValue": 50 })],
            );
            assert_eq!(
                process_json(&first_result),
                json!({
                    "currentJSON": { "brightness": 50 },
                    "textDelta": r#"{"brightness":50"#,
                })
            );

            let second_result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.enabled", "boolValue": true })],
            );
            assert_eq!(
                process_json(&second_result),
                json!({
                    "currentJSON": { "brightness": 50, "enabled": true },
                    "textDelta": r#","enabled":true"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should accumulate multiple args in a single call
        #[test]
        fn should_accumulate_multiple_args_in_a_single_call() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![
                    json!({ "jsonPath": "$.brightness", "numberValue": 50 }),
                    json!({ "jsonPath": "$.enabled", "boolValue": false }),
                    json!({ "jsonPath": "$.nickname", "nullValue": {} }),
                ],
            );

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "brightness": 50, "enabled": false, "nickname": null },
                    "textDelta": r#"{"brightness":50,"enabled":false,"nickname":null"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should escape special characters in continued strings
        #[test]
        fn should_escape_special_characters_in_continued_strings() {
            let mut accumulator = GoogleJsonAccumulator::new();

            process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.query",
                    "stringValue": "Boston \"Lo",
                    "willContinue": true,
                })],
            );

            let continuation_result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.query", "stringValue": "gan\"" })],
            );

            assert_eq!(
                process_json(&continuation_result),
                json!({
                    "currentJSON": { "query": "Boston \"Logan\"" },
                    "textDelta": "gan\\\"\"",
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should skip args with empty jsonPath after stripping $. prefix
        #[test]
        fn should_skip_args_with_empty_json_path_after_stripping_prefix() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.", "stringValue": "ignored" })],
            );

            assert_eq!(
                process_json(&result),
                json!({ "currentJSON": {}, "textDelta": "" })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should treat a value-less arg for a new path as an empty object
        #[test]
        fn should_treat_a_value_less_arg_for_a_new_path_as_an_empty_object() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(&mut accumulator, vec![json!({ "jsonPath": "$.something" })]);

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "something": {} },
                    "textDelta": "{\"something\":{",
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › flat paths › should return empty textDelta for empty partialArgs array
        #[test]
        fn should_return_empty_text_delta_for_empty_partial_args_array() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(&mut accumulator, vec![]);

            assert_eq!(
                process_json(&result),
                json!({ "currentJSON": {}, "textDelta": "" })
            );
        }
    }

    mod prototype_pollution_protection {
        use super::*;

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › prototype pollution protection › should not pollute Object.prototype through __proto__ path segments
        #[test]
        fn should_not_pollute_object_prototype_through_proto_path_segments() {
            // Rust has no `Object.prototype` to pollute; the accumulated
            // object is asserted the same way (an own `__proto__` key).
            let polluted_key = "pollutedByGoogleAccumulatorTest";
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": format!("$.__proto__.{polluted_key}"),
                    "stringValue": "true",
                })],
            );

            assert_eq!(
                result.current_json["__proto__"][polluted_key],
                json!("true")
            );
            assert_eq!(
                result.current_json,
                json!({ "__proto__": { "pollutedByGoogleAccumulatorTest": "true" } })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › prototype pollution protection › should not pollute Object.prototype through constructor.prototype path segments
        #[test]
        fn should_not_pollute_object_prototype_through_constructor_prototype_path_segments() {
            let polluted_key = "pollutedByGoogleConstructorTest";
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": format!("$.constructor.prototype.{polluted_key}"),
                    "stringValue": "true",
                })],
            );

            assert_eq!(
                result.current_json,
                json!({
                    "constructor": {
                        "prototype": { "pollutedByGoogleConstructorTest": "true" },
                    },
                })
            );
        }
    }

    mod nested_paths {
        use super::*;

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › nested paths › should build nested object from dotted jsonPath
        #[test]
        fn should_build_nested_object_from_dotted_json_path() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.recipe.name", "stringValue": "Lasagna" })],
            );

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "recipe": { "name": "Lasagna" } },
                    "textDelta": r#"{"recipe":{"name":"Lasagna""#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › nested paths › should build nested object with array from indexed jsonPath
        #[test]
        fn should_build_nested_object_with_array_from_indexed_json_path() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let amount_result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.ingredients[0].amount",
                    "stringValue": "16 oz",
                })],
            );
            assert_eq!(
                process_json(&amount_result),
                json!({
                    "currentJSON": { "recipe": { "ingredients": [{ "amount": "16 oz" }] } },
                    "textDelta": r#"{"recipe":{"ingredients":[{"amount":"16 oz""#,
                })
            );

            let name_result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.ingredients[0].name",
                    "stringValue": "Lasagna noodles",
                })],
            );
            assert_eq!(
                process_json(&name_result),
                json!({
                    "currentJSON": {
                        "recipe": {
                            "ingredients": [{ "amount": "16 oz", "name": "Lasagna noodles" }],
                        },
                    },
                    "textDelta": r#","name":"Lasagna noodles""#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › nested paths › should accumulate multiple array elements across chunks
        #[test]
        fn should_accumulate_multiple_array_elements_across_chunks() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let mut deltas: Vec<String> = Vec::new();

            let result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.ingredients[0].amount",
                    "stringValue": "16 oz",
                })],
            );
            deltas.push(result.text_delta);

            let result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.ingredients[0].name",
                    "stringValue": "Noodles",
                })],
            );
            deltas.push(result.text_delta);

            let result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.ingredients[1].amount",
                    "stringValue": "1 lb",
                })],
            );
            deltas.push(result.text_delta.clone());
            assert_eq!(result.text_delta, r#"},{"amount":"1 lb""#);

            let result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.ingredients[1].name",
                    "stringValue": "Beef",
                })],
            );
            deltas.push(result.text_delta.clone());
            assert_eq!(result.text_delta, r#","name":"Beef""#);

            assert_eq!(
                result.current_json,
                json!({
                    "recipe": {
                        "ingredients": [
                            { "amount": "16 oz", "name": "Noodles" },
                            { "amount": "1 lb", "name": "Beef" },
                        ],
                    },
                })
            );

            let FinalizeResult {
                final_json,
                closing_delta,
            } = accumulator.finalize();
            deltas.push(closing_delta);
            assert_eq!(deltas.join(""), final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › nested paths › should handle string continuation on nested paths
        #[test]
        fn should_handle_string_continuation_on_nested_paths() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let start_result = process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.steps[0]",
                    "stringValue": "Preheat oven",
                    "willContinue": true,
                })],
            );
            assert_eq!(
                start_result.text_delta,
                r#"{"recipe":{"steps":["Preheat oven"#
            );

            let continuation_result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.recipe.steps[0]", "stringValue": " to 375°F." })],
            );
            assert_eq!(
                process_json(&continuation_result),
                json!({
                    "currentJSON": { "recipe": { "steps": ["Preheat oven to 375°F."] } },
                    "textDelta": " to 375°F.\"",
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › nested paths › should handle mixed nested and flat paths
        #[test]
        fn should_handle_mixed_nested_and_flat_paths() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let location_result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.location", "stringValue": "Boston" })],
            );
            assert_eq!(location_result.text_delta, r#"{"location":"Boston""#);

            let details_result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.details.zip", "stringValue": "02101" })],
            );
            assert_eq!(
                process_json(&details_result),
                json!({
                    "currentJSON": { "details": { "zip": "02101" }, "location": "Boston" },
                    "textDelta": r#","details":{"zip":"02101""#,
                })
            );

            assert_eq!(
                finalize_json(&accumulator.finalize()),
                json!({
                    "closingDelta": "}}",
                    "finalJSON": r#"{"location":"Boston","details":{"zip":"02101"}}"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › nested paths › should handle array elements that are direct string values
        #[test]
        fn should_handle_array_elements_that_are_direct_string_values() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let first_step = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.steps[0]", "stringValue": "Step one" })],
            );
            assert_eq!(first_step.text_delta, r#"{"steps":["Step one""#);

            let second_step = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.steps[1]", "stringValue": "Step two" })],
            );
            assert_eq!(
                process_json(&second_step),
                json!({
                    "currentJSON": { "steps": ["Step one", "Step two"] },
                    "textDelta": r#","Step two""#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › nested paths › should handle deeply nested paths
        #[test]
        fn should_handle_deeply_nested_paths() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.a.b.c.d", "stringValue": "deep" })],
            );

            assert_eq!(
                process_json(&result),
                json!({
                    "currentJSON": { "a": { "b": { "c": { "d": "deep" } } } },
                    "textDelta": r#"{"a":{"b":{"c":{"d":"deep""#,
                })
            );

            assert_eq!(
                finalize_json(&accumulator.finalize()),
                json!({
                    "closingDelta": "}}}}",
                    "finalJSON": r#"{"a":{"b":{"c":{"d":"deep"}}}}"#,
                })
            );
        }
    }

    mod empty_containers {
        use super::*;

        fn accumulate(chunks: Vec<Vec<Value>>) -> (Value, String, String) {
            let mut accumulator = GoogleJsonAccumulator::new();
            let mut deltas: Vec<String> = Vec::new();
            let mut current_json = json!({});
            for chunk in chunks {
                let result = process(&mut accumulator, chunk);
                current_json = result.current_json.clone();
                deltas.push(result.text_delta);
            }
            let FinalizeResult {
                final_json,
                closing_delta,
            } = accumulator.finalize();
            deltas.push(closing_delta);
            (current_json, deltas.join(""), final_json)
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › empty containers › should keep empty arrays, empty objects, and nested empty arrays
        #[test]
        fn should_keep_empty_arrays_empty_objects_and_nested_empty_arrays() {
            let (current_json, text, final_json) = accumulate(vec![
                vec![json!({ "jsonPath": "$.id", "stringValue": "x" })],
                vec![json!({ "jsonPath": "$.emptyArr[]" })],
                vec![json!({ "jsonPath": "$.emptyObj" })],
                vec![json!({ "jsonPath": "$.emptyStr", "stringValue": "" })],
                vec![json!({ "jsonPath": "$.nested.tags[]" })],
                vec![json!({ "jsonPath": "$.zero", "numberValue": 0 })],
                vec![json!({ "jsonPath": "$.no", "boolValue": false })],
            ]);

            assert_eq!(
                current_json,
                json!({
                    "emptyArr": [],
                    "emptyObj": {},
                    "emptyStr": "",
                    "id": "x",
                    "nested": { "tags": [] },
                    "no": false,
                    "zero": 0,
                })
            );
            let expected = r#"{"id":"x","emptyArr":[],"emptyObj":{},"emptyStr":"","nested":{"tags":[]},"zero":0,"no":false}"#;
            assert_eq!(final_json, expected);
            assert_eq!(text, expected);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › empty containers › should keep an empty container as the last argument
        #[test]
        fn should_keep_an_empty_container_as_the_last_argument() {
            let (_, text, final_json) = accumulate(vec![
                vec![json!({ "jsonPath": "$.id", "stringValue": "x", "willContinue": true })],
                vec![json!({ "jsonPath": "$.nested.tags[]" })],
            ]);

            assert_eq!(final_json, r#"{"id":"x","nested":{"tags":[]}}"#);
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › empty containers › should ignore an array terminator after the array elements
        #[test]
        fn should_ignore_an_array_terminator_after_the_array_elements() {
            let (_, text, final_json) = accumulate(vec![
                vec![
                    json!({ "jsonPath": "$.tables[0]", "stringValue": "orders", "willContinue": true }),
                ],
                vec![json!({ "jsonPath": "$.tables[0]" })],
                vec![json!({ "jsonPath": "$.tables[1]", "stringValue": "customers" })],
                vec![json!({ "jsonPath": "$.tables[]" })],
            ]);

            assert_eq!(final_json, r#"{"tables":["orders","customers"]}"#);
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › empty containers › should ignore a string terminator
        #[test]
        fn should_ignore_a_string_terminator() {
            let (_, text, final_json) = accumulate(vec![
                vec![
                    json!({ "jsonPath": "$.location", "stringValue": "Boston", "willContinue": true }),
                ],
                vec![json!({ "jsonPath": "$.location" })],
            ]);

            assert_eq!(final_json, r#"{"location":"Boston"}"#);
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › empty containers › should continue into an empty container when children follow
        #[test]
        fn should_continue_into_an_empty_container_when_children_follow() {
            let (_, text, final_json) = accumulate(vec![
                vec![json!({ "jsonPath": "$.recipe" })],
                vec![json!({ "jsonPath": "$.recipe.name", "stringValue": "Lasagna" })],
                vec![json!({ "jsonPath": "$.recipe.steps[]" })],
                vec![json!({ "jsonPath": "$.recipe.steps[0]", "stringValue": "Cook." })],
            ]);

            assert_eq!(
                final_json,
                r#"{"recipe":{"name":"Lasagna","steps":["Cook."]}}"#
            );
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › empty containers › should ignore value-less root paths
        #[test]
        fn should_ignore_value_less_root_paths() {
            let (_, text, final_json) = accumulate(vec![
                vec![json!({ "jsonPath": "$" })],
                vec![json!({ "jsonPath": "$[]" })],
                vec![json!({ "jsonPath": "$.id", "stringValue": "x" })],
            ]);

            assert_eq!(final_json, r#"{"id":"x"}"#);
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › empty containers › should treat a path ending in {} as the end of an object
        #[test]
        fn should_treat_an_object_terminator_as_the_end_of_an_object() {
            let (_, text, final_json) = accumulate(vec![
                vec![
                    json!({ "jsonPath": "$.destination.to", "stringValue": "board", "willContinue": true }),
                ],
                vec![json!({ "jsonPath": "$.destination.to", "stringValue": "" })],
                vec![json!({ "jsonPath": "$.destination{}" })],
                vec![
                    json!({ "jsonPath": "$.items[0].name", "stringValue": "a", "willContinue": true }),
                ],
                vec![json!({ "jsonPath": "$.items[0].name", "stringValue": "" })],
                vec![json!({ "jsonPath": "$.items[0]{}" })],
                vec![json!({ "jsonPath": "$.options{}" })],
            ]);

            assert_eq!(
                final_json,
                r#"{"destination":{"to":"board"},"items":[{"name":"a"}],"options":{}}"#
            );
            assert_eq!(text, final_json);
        }
    }

    mod dotted_indexes {
        use super::*;

        fn accumulate(args: Vec<Value>) -> (String, String) {
            let mut accumulator = GoogleJsonAccumulator::new();
            let mut text = String::new();
            for arg in args {
                text.push_str(&process(&mut accumulator, vec![arg]).text_delta);
            }
            let FinalizeResult {
                final_json,
                closing_delta,
            } = accumulator.finalize();
            text.push_str(&closing_delta);
            (final_json, text)
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › array index bounds › should skip dotted indexes that leave a gap in an existing array
        #[test]
        fn should_skip_dotted_indexes_that_leave_a_gap_in_an_existing_array() {
            let (final_json, text) = accumulate(vec![
                json!({ "jsonPath": "$.items[0]", "stringValue": "a" }),
                json!({ "jsonPath": "$.items.3", "stringValue": "ignored" }),
                json!({ "jsonPath": "$.items[1]", "stringValue": "b" }),
            ]);

            assert_eq!(final_json, r#"{"items":["a","b"]}"#);
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › array index bounds › should skip dotted indexes that leave a gap in nested arrays
        #[test]
        fn should_skip_dotted_indexes_that_leave_a_gap_in_nested_arrays() {
            let (final_json, text) = accumulate(vec![
                json!({ "jsonPath": "$.rows[0][0]", "numberValue": 1 }),
                json!({ "jsonPath": "$.rows.0.3", "numberValue": 2 }),
                json!({ "jsonPath": "$.rows.3.name", "stringValue": "ignored" }),
                json!({ "jsonPath": "$.rows[0][1]", "numberValue": 3 }),
            ]);

            assert_eq!(final_json, r#"{"rows":[[1,3]]}"#);
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › array index bounds › should skip dotted indexes that leave a gap in an empty array
        #[test]
        fn should_skip_dotted_indexes_that_leave_a_gap_in_an_empty_array() {
            let (final_json, text) = accumulate(vec![
                json!({ "jsonPath": "$.items[]" }),
                json!({ "jsonPath": "$.items.2" }),
                json!({ "jsonPath": "$.items[0]", "numberValue": 1 }),
            ]);

            assert_eq!(final_json, r#"{"items":[1]}"#);
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › array index bounds › should stream contiguous dotted indexes in existing arrays
        #[test]
        fn should_stream_contiguous_dotted_indexes_in_existing_arrays() {
            let (final_json, text) = accumulate(vec![
                json!({ "jsonPath": "$.rows[0][0]", "stringValue": "a", "willContinue": true }),
                json!({ "jsonPath": "$.rows.0.0", "stringValue": "b" }),
                json!({ "jsonPath": "$.rows.0.1", "stringValue": "c" }),
                json!({ "jsonPath": "$.rows.1[0]", "stringValue": "d" }),
            ]);

            assert_eq!(final_json, r#"{"rows":[["ab","c"],["d"]]}"#);
            assert_eq!(text, final_json);
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › array index bounds › should preserve dotted object key %s
        #[test]
        fn should_preserve_dotted_object_keys() {
            for key in ["0", "3", "01", "-0", "1e0"] {
                let (final_json, text) = accumulate(vec![json!({
                    "jsonPath": format!("$.items.{key}.name"),
                    "stringValue": "a",
                })]);

                let expected = json!({ "items": { key: { "name": "a" } } });
                assert_eq!(
                    serde_json::from_str::<Value>(&final_json).unwrap(),
                    expected
                );
                assert_eq!(text, final_json);
            }
        }
    }

    mod finalize {
        use super::*;

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › finalize › should produce closing delta for a continued string
        #[test]
        fn should_produce_closing_delta_for_a_continued_string() {
            let mut accumulator = GoogleJsonAccumulator::new();
            process(
                &mut accumulator,
                vec![
                    json!({ "jsonPath": "$.location", "stringValue": "Boston", "willContinue": true }),
                ],
            );

            assert_eq!(
                finalize_json(&accumulator.finalize()),
                json!({
                    "closingDelta": r#""}"#,
                    "finalJSON": r#"{"location":"Boston"}"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › finalize › should produce closing delta for a complete string
        #[test]
        fn should_produce_closing_delta_for_a_complete_string() {
            let mut accumulator = GoogleJsonAccumulator::new();
            process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.location", "stringValue": "Boston" })],
            );

            assert_eq!(
                finalize_json(&accumulator.finalize()),
                json!({
                    "closingDelta": "}",
                    "finalJSON": r#"{"location":"Boston"}"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › finalize › should produce closing delta for multiple args
        #[test]
        fn should_produce_closing_delta_for_multiple_args() {
            let mut accumulator = GoogleJsonAccumulator::new();
            process(
                &mut accumulator,
                vec![
                    json!({ "jsonPath": "$.brightness", "numberValue": 50 }),
                    json!({ "jsonPath": "$.enabled", "boolValue": true }),
                ],
            );

            assert_eq!(
                finalize_json(&accumulator.finalize()),
                json!({
                    "closingDelta": "}",
                    "finalJSON": r#"{"brightness":50,"enabled":true}"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › finalize › should produce closing delta for continued string with continuation
        #[test]
        fn should_produce_closing_delta_for_continued_string_with_continuation() {
            let mut accumulator = GoogleJsonAccumulator::new();
            process(
                &mut accumulator,
                vec![
                    json!({ "jsonPath": "$.location", "stringValue": "Boston", "willContinue": true }),
                ],
            );
            process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.location", "stringValue": ", MA" })],
            );

            assert_eq!(
                finalize_json(&accumulator.finalize()),
                json!({
                    "closingDelta": "}",
                    "finalJSON": r#"{"location":"Boston, MA"}"#,
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › finalize › should handle empty accumulator
        #[test]
        fn should_handle_empty_accumulator() {
            let accumulator = GoogleJsonAccumulator::new();
            assert_eq!(
                finalize_json(&accumulator.finalize()),
                json!({ "closingDelta": "{}", "finalJSON": "{}" })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › finalize › should finalize nested structure to proper JSON
        #[test]
        fn should_finalize_nested_structure_to_proper_json() {
            let mut accumulator = GoogleJsonAccumulator::new();
            process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.ingredients[0].name",
                    "stringValue": "Noodles",
                })],
            );
            process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.recipe.name", "stringValue": "Lasagna" })],
            );

            let FinalizeResult { final_json, .. } = accumulator.finalize();
            assert_eq!(
                serde_json::from_str::<Value>(&final_json).unwrap(),
                json!({
                    "recipe": {
                        "ingredients": [{ "name": "Noodles" }],
                        "name": "Lasagna",
                    },
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › finalize › should finalize nested arrays with string continuation
        #[test]
        fn should_finalize_nested_arrays_with_string_continuation() {
            let mut accumulator = GoogleJsonAccumulator::new();
            process(
                &mut accumulator,
                vec![json!({
                    "jsonPath": "$.recipe.steps[0]",
                    "stringValue": "Preheat",
                    "willContinue": true,
                })],
            );
            process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.recipe.steps[0]", "stringValue": " oven." })],
            );
            process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.recipe.steps[1]", "stringValue": "Cook." })],
            );

            let FinalizeResult { final_json, .. } = accumulator.finalize();
            assert_eq!(
                serde_json::from_str::<Value>(&final_json).unwrap(),
                json!({ "recipe": { "steps": ["Preheat oven.", "Cook."] } })
            );
        }
    }

    mod concatenation_invariant {
        use super::*;

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › concatenation invariant › flat args: concatenated deltas + closingDelta === JSON.stringify
        #[test]
        fn flat_args_concatenated_deltas_closing_delta_json_stringify() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let mut deltas: Vec<String> = Vec::new();

            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.brightness", "numberValue": 50 })],
            );
            deltas.push(result.text_delta);

            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.enabled", "boolValue": true })],
            );
            deltas.push(result.text_delta);

            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.name", "stringValue": "test" })],
            );
            deltas.push(result.text_delta);

            let FinalizeResult {
                final_json,
                closing_delta,
            } = accumulator.finalize();
            deltas.push(closing_delta);
            assert_eq!(deltas.join(""), final_json);
            assert_eq!(
                serde_json::from_str::<Value>(&final_json).unwrap(),
                json!({ "brightness": 50, "enabled": true, "name": "test" })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › concatenation invariant › nested args: concatenated deltas + closingDelta === JSON.stringify
        #[test]
        fn nested_args_concatenated_deltas_closing_delta_json_stringify() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let mut deltas: Vec<String> = Vec::new();

            for arg in [
                json!({ "jsonPath": "$.recipe.ingredients[0].amount", "stringValue": "16 oz" }),
                json!({ "jsonPath": "$.recipe.ingredients[0].name", "stringValue": "Noodles" }),
                json!({ "jsonPath": "$.recipe.ingredients[1].amount", "stringValue": "1 lb" }),
                json!({ "jsonPath": "$.recipe.ingredients[1].name", "stringValue": "Beef" }),
                json!({ "jsonPath": "$.recipe.name", "stringValue": "Lasagna" }),
                json!({
                    "jsonPath": "$.recipe.steps[0]",
                    "stringValue": "Preheat",
                    "willContinue": true,
                }),
                json!({ "jsonPath": "$.recipe.steps[0]", "stringValue": " oven." }),
                json!({ "jsonPath": "$.recipe.steps[1]", "stringValue": "Cook." }),
            ] {
                let result = process(&mut accumulator, vec![arg]);
                deltas.push(result.text_delta);
            }

            let FinalizeResult {
                final_json,
                closing_delta,
            } = accumulator.finalize();
            deltas.push(closing_delta);
            assert_eq!(deltas.join(""), final_json);
            assert_eq!(
                serde_json::from_str::<Value>(&final_json).unwrap(),
                json!({
                    "recipe": {
                        "ingredients": [
                            { "amount": "16 oz", "name": "Noodles" },
                            { "amount": "1 lb", "name": "Beef" },
                        ],
                        "name": "Lasagna",
                        "steps": ["Preheat oven.", "Cook."],
                    },
                })
            );
        }

        /// upstream: @ai-sdk/google src/google-json-accumulator.test.ts › GoogleJSONAccumulator › concatenation invariant › willContinue strings: concatenated deltas + closingDelta === JSON.stringify
        #[test]
        fn will_continue_strings_concatenated_deltas_closing_delta_json_stringify() {
            let mut accumulator = GoogleJsonAccumulator::new();
            let mut deltas: Vec<String> = Vec::new();

            let result = process(
                &mut accumulator,
                vec![
                    json!({ "jsonPath": "$.location", "stringValue": "Bos", "willContinue": true }),
                ],
            );
            deltas.push(result.text_delta);

            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.location", "stringValue": "ton" })],
            );
            deltas.push(result.text_delta);

            let result = process(
                &mut accumulator,
                vec![json!({ "jsonPath": "$.count", "numberValue": 42 })],
            );
            deltas.push(result.text_delta);

            let FinalizeResult {
                final_json,
                closing_delta,
            } = accumulator.finalize();
            deltas.push(closing_delta);
            assert_eq!(deltas.join(""), final_json);
        }
    }
}

// ── Older port (previously the inline test in `google/utils.rs`) ──

mod older_utils {
    use super::*;

    /// partial: `should accumulate a complete string arg (no willContinue)`; full port in src/google/tests/json_accumulator.rs.
    #[test]
    fn smoke() {
        let mut acc = GoogleJsonAccumulator::new();
        let r = acc
            .process_partial_args(&[PartialArg {
                json_path: "$.location".to_string(),
                string_value: Some("Boston".to_string()),
                ..Default::default()
            }])
            .unwrap();
        assert_eq!(r.text_delta, "{\"location\":\"Boston\"");
        assert_eq!(r.current_json["location"], "Boston");
    }
}
