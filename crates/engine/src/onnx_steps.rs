//! Lets MangaOCR's decoder go on from what it has already worked out.
//!
//! The published decoder takes the picture's features and all tokens so far at each step, and works
//! everything out again to learn one more token. A graphics card spent most of a page's reading on
//! that. The same operations and weights are arranged here so that nothing is done twice:
//!
//! - The encoder also ends with the keys and values that the decoder's attention makes of the
//!   picture. They stay the same for all steps.
//! - The decoder takes one token and its place, and the keys and values of the tokens before it.
//!   This memory has a fixed size, because DirectML prepares a graph once for each size it sees. It
//!   moves on like a window: the newest token is always last, and `mask` hides the empty places
//!   before the first one with a very low number that is added to their attention scores.
//! - One run makes several steps, each with the best token of the one before. The memory is only
//!   put together at the end of a run; a step looks at it and at the run's own tokens separately.

use crate::onnx_float::{Attribute, FLOAT, Graph, INT64, Numbers, Op, Tensor, value_info};
use std::collections::HashSet;

/// Layers of the decoder.
const LAYERS: usize = 2;
const HEADS: usize = 12;
/// Numbers in a key or value of one head.
const WIDTH: usize = 64;
const TOKENS: u64 = 6144;

pub const TOKEN: &str = "input_ids";
pub const PLACES: &str = "places";
pub const MASK: &str = "mask";
pub const SCORES: &str = "logits";

/// How much one run takes and gives.
#[derive(Clone, Copy)]
pub struct Sizes {
    /// Pictures the encoder looks at in one run.
    pub looked: usize,
    /// Such runs whose pictures the decoder reads at once.
    pub looks: usize,
    /// Places the encoder makes of a picture.
    pub seen: usize,
    /// Tokens the memory holds.
    pub memory: usize,
    /// Tokens found in one run.
    pub steps: usize,
}

impl Sizes {
    /// Readings that go on at once.
    pub const fn rows(self) -> usize {
        self.looked * self.looks
    }
}

/// A key or a value of one layer.
#[derive(Clone, Copy)]
struct Part {
    layer: usize,
    key: bool,
}

fn parts() -> impl Iterator<Item = Part> {
    (0..LAYERS).flat_map(|layer| [true, false].map(|key| Part { layer, key }))
}

impl Part {
    fn name(self, what: &str) -> String {
        let kind = if self.key { "key" } else { "value" };
        format!("{what}_{kind}_{}", self.layer)
    }

    /// Keys lie with their places last, as the published decoder turns them for its product.
    fn sizes(self, rows: usize, places: usize) -> [usize; 4] {
        if self.key {
            [rows, HEADS, WIDTH, places]
        } else {
            [rows, HEADS, places, WIDTH]
        }
    }

    /// The axis its places lie along.
    fn along(self) -> u64 {
        if self.key { 3 } else { 2 }
    }

    fn info(self, what: &str, rows: usize, places: usize) -> Vec<u8> {
        let sizes = self.sizes(rows, places).map(|size| size as u64);
        value_info(&self.name(what), FLOAT, &sizes)
    }

    /// The published name of what the attention multiplies: the keys turned and scaled, the
    /// values turned.
    fn made(self, kind: &str) -> String {
        let step = if self.key { "Mul_1" } else { "Transpose_1" };
        attention(self.layer, kind, step)
    }
}

/// What the encoder makes of its pictures.
pub fn picture() -> impl Iterator<Item = String> {
    parts().map(|part| part.name("picture"))
}

/// The name by which the decoder takes that of one of the encoder's runs.
pub fn look(name: &str, run: usize) -> String {
    format!("{name}_{run}")
}

/// What the decoder remembers: the name it takes it by, the name it gives it by, and the size.
pub fn memory(sizes: Sizes) -> impl Iterator<Item = (String, String, [usize; 4])> {
    parts().map(move |part| {
        let size = part.sizes(sizes.rows(), sizes.memory);
        (part.name("past"), part.name("next"), size)
    })
}

fn whole(name: &str, numbers: &[i64]) -> Tensor {
    Tensor {
        dims: vec![numbers.len() as u64],
        kind: INT64,
        name: name.into(),
        data: numbers.iter().flat_map(|n| n.to_le_bytes()).collect(),
    }
}

fn attention(layer: usize, kind: &str, step: &str) -> String {
    format!("/decoder/bert/encoder/layer.{layer}/{kind}/self/{step}_output_0")
}

impl Graph {
    fn add(&mut self, kind: &str, inputs: &[&str], output: &str, attributes: &[(&str, u64)]) {
        let inputs = inputs.iter().map(|input| (*input).to_owned()).collect();
        let mut op = Op::new(kind, inputs, output);
        let attributes = attributes.iter().map(|(name, v)| Attribute::int(name, *v));
        op.attributes.extend(attributes);
        self.ops.push(op);
    }

    fn join(&mut self, inputs: &[String], output: &str, along: u64) {
        let inputs: Vec<&str> = inputs.iter().map(String::as_str).collect();
        self.add("Concat", &inputs, output, &[("axis", along)]);
    }

    /// The places `from..to` of a value along one axis.
    fn cut(&mut self, input: &str, output: &str, along: u64, [from, to]: [usize; 2]) {
        let bounds = [("from", from as u64), ("to", to as u64), ("along", along)];
        let bounds = bounds.map(|(name, at)| {
            let bound = whole(&format!("{output}_{name}"), &[at as i64]);
            let name = bound.name.clone();
            self.weights.insert(name.clone(), bound);
            name
        });
        self.add(
            "Slice",
            &[input, &bounds[0], &bounds[1], &bounds[2]],
            output,
            &[],
        );
    }
}

/// The encoder and the decoder in `numbers`. The decoder never works in bytes: there the scale of
/// a product comes from all rows, so that readings would change each other's text.
pub fn split(
    encoder: &[u8],
    decoder: &[u8],
    numbers: Numbers,
    sizes: Sizes,
) -> Result<[Vec<u8>; 2], String> {
    let (mut seeing, mut reading) = (Graph::of(encoder)?, Graph::of(decoder)?);
    let floats = match numbers {
        Numbers::Bytes => Numbers::Floats,
        _ => numbers,
    };
    seeing.work_in(numbers)?;
    reading.work_in(floats)?;
    look_once(&mut seeing, &mut reading, sizes)?;
    remember(&mut reading, sizes)?;
    Ok([
        seeing.finish(encoder, numbers)?,
        reading.finish(decoder, floats)?,
    ])
}

/// Moves the decoder's keys and values of the picture into the encoder.
fn look_once(seeing: &mut Graph, reading: &mut Graph, sizes: Sizes) -> Result<(), String> {
    seeing.outputs.clear();
    for part in parts() {
        let name = part.name("picture");
        let own = |what: &str| format!("{name}_{what}");
        let kind = if part.key { "key" } else { "value" };
        // The weights under new names: theirs are unique in their own file only.
        for (step, new) in [("MatMul", "weight"), ("Add", "bias")] {
            let made = attention(part.layer, "crossattention", &format!("{kind}/{step}"));
            let op = reading.op(&made)?;
            let weight = op
                .inputs
                .iter()
                .find_map(|input| reading.weights.get(input));
            let mut weight = weight.ok_or(format!("{made} has no weights"))?.clone();
            weight.name = own(new);
            seeing.weights.insert(weight.name.clone(), weight);
        }
        let heads = [-1, sizes.seen as i64, HEADS as i64, WIDTH as i64];
        let heads = whole(&own("heads"), &heads);
        seeing.weights.insert(heads.name.clone(), heads);
        let last = "last_hidden_state";
        seeing.add("MatMul", &[last, &own("weight")], &own("product"), &[]);
        seeing.add("Add", &[&own("product"), &own("bias")], &own("sum"), &[]);
        seeing.add("Reshape", &[&own("sum"), &own("heads")], &own("split"), &[]);
        let turn = if part.key {
            "Transpose_2"
        } else {
            "Transpose_1"
        };
        let mut turn = reading
            .op(&attention(part.layer, "crossattention", turn))?
            .clone();
        turn.inputs = vec![own("split")];
        turn.name = own("turn");
        turn.outputs = vec![if part.key {
            own("turned")
        } else {
            name.clone()
        }];
        seeing.ops.push(turn);
        if part.key {
            // The published decoder takes this from the size of the keys.
            let scale = (1.0 / (WIDTH as f32).sqrt()).sqrt();
            let scale = Tensor::of(own("scale"), vec![], &[scale]);
            seeing.weights.insert(scale.name.clone(), scale);
            seeing.add("Mul", &[&own("turned"), &own("scale")], &name, &[]);
        }
        seeing
            .outputs
            .push(part.info("picture", sizes.looked, sizes.seen));
        let looks: Vec<String> = (0..sizes.looks).map(|run| look(&name, run)).collect();
        let size = part.sizes(sizes.looked, sizes.seen).map(|size| size as u64);
        for look in &looks {
            reading.inputs.push(value_info(look, FLOAT, &size));
        }
        reading.replace(&part.made("crossattention"), &name);
        reading.join(&looks, &name, 0);
    }
    // The mask of the picture says that all of it counts.
    for layer in 0..LAYERS {
        let of = |step: &str| attention(layer, "crossattention", step);
        reading.replace(&of("Add"), &of("MatMul"));
    }
    Ok(())
}

/// Puts the decoder's operations into the graph once for each step of a run.
fn remember(graph: &mut Graph, sizes: Sizes) -> Result<(), String> {
    let Sizes { memory, steps, .. } = sizes;
    let rows = sizes.rows();
    graph.replace("/decoder/bert/embeddings/Slice_output_0", PLACES);
    let mut once = std::mem::take(&mut graph.ops);
    let looks = once.extract_if(.., |op| picture().any(|name| op.outputs[0] == name));
    graph.ops = looks.collect();
    // Taken together below.
    let looked: Vec<String> = (0..LAYERS)
        .flat_map(|layer| ["MatMul", "Add", "MatMul_1"].map(|s| attention(layer, "attention", s)))
        .collect();
    once.retain(|op| !op.outputs.iter().any(|made| looked.contains(made)));
    let made: HashSet<String> = once
        .iter()
        .flat_map(|op| &op.outputs)
        .chain(&looked)
        .cloned()
        .collect();
    // With one token there is nothing to turn between splitting into heads and back: one change of
    // size does both, where the card would copy the values.
    let [heads, width, all] = [HEADS, WIDTH, rows].map(|size| size as i64);
    let one = [
        ("Reshape", "Transpose", vec![all, heads, 1, width]),
        ("Reshape_1", "Transpose_2", vec![all, heads, width, 1]),
        ("Reshape_2", "Transpose_1", vec![all, heads, 1, width]),
        ("Transpose_3", "Reshape_3", vec![all, 1, heads * width]),
    ];
    for (first, second, size) in one {
        let size = whole(&format!("one_{second}"), &size);
        for (layer, kind) in (0..LAYERS).flat_map(|l| [(l, "attention"), (l, "crossattention")]) {
            let made = |step: &str| attention(layer, kind, step);
            // The picture's keys and values are no longer made here.
            let from = once.iter().find(|op| op.outputs[0] == made(first));
            let Some(from) = from.map(|op| op.inputs[0].clone()) else {
                continue;
            };
            once.retain(|op| op.outputs[0] != made(first));
            let to = once.iter_mut().find(|op| op.outputs[0] == made(second));
            let to = to.ok_or(format!("The model has no {}", made(second)))?;
            *to = Op::new("Reshape", vec![from, size.name.clone()], &made(second));
        }
        graph.weights.insert(size.name.clone(), size);
    }
    let of = |name: &str, step: usize| format!("{name}@{step}");

    for step in 0..steps {
        let place = whole(&of("step", step), &[step as i64]);
        graph.add(
            "Gather",
            &[PLACES, &place.name],
            &of(PLACES, step),
            &[("axis", 0)],
        );
        graph.weights.insert(place.name.clone(), place);
        if step > 0 {
            let best = [("axis", 2), ("keepdims", 0)];
            graph.add("ArgMax", &[&of(SCORES, step - 1)], &of(TOKEN, step), &best);
        }
        for op in &once {
            // The scores of the tokens before are needed from here on.
            let layer =
                (0..LAYERS).find(|&l| *op.outputs[0] == attention(l, "attention", "Softmax"));
            if let Some(layer) = layer {
                let its = |name: &str| of(&attention(layer, "attention", name), step);
                let key = Part { layer, key: true };
                let sofar = |part: Part| -> Vec<String> {
                    let made = part.made("attention");
                    (0..=step).map(|step| of(&made, step)).collect()
                };
                graph.join(&sofar(key), &its("run_keys"), key.along());
                let query = its("Mul");
                graph.add(
                    "MatMul",
                    &[&query, &key.name("past")],
                    &its("past_scores"),
                    &[],
                );
                graph.add(
                    "Add",
                    &[&its("past_scores"), MASK],
                    &its("past_masked"),
                    &[],
                );
                graph.add(
                    "MatMul",
                    &[&query, &its("run_keys")],
                    &its("run_scores"),
                    &[],
                );
                graph.join(&[its("past_masked"), its("run_scores")], &its("Add"), 3);
            }
            let mut op = op.clone();
            op.name = of(&op.name, step);
            for input in &mut op.inputs {
                if made.contains(input) || input == PLACES || (input == TOKEN && step > 0) {
                    *input = of(input, step);
                }
            }
            for output in &mut op.outputs {
                *output = of(output, step);
            }
            graph.ops.push(op);
            if let Some(layer) = layer {
                let its = |name: &str| of(&attention(layer, "attention", name), step);
                let value = Part { layer, key: false };
                let made = value.made("attention");
                let sofar: Vec<String> = (0..=step).map(|step| of(&made, step)).collect();
                graph.join(&sofar, &its("run_values"), value.along());
                let shares = its("Softmax");
                graph.cut(&shares, &its("past_shares"), 3, [0, memory]);
                graph.cut(&shares, &its("run_shares"), 3, [memory, memory + step + 1]);
                let past = value.name("past");
                graph.add(
                    "MatMul",
                    &[&its("past_shares"), &past],
                    &its("of_past"),
                    &[],
                );
                graph.add(
                    "MatMul",
                    &[&its("run_shares"), &its("run_values")],
                    &its("of_run"),
                    &[],
                );
                graph.add(
                    "Add",
                    &[&its("of_past"), &its("of_run")],
                    &its("MatMul_1"),
                    &[],
                );
            }
        }
    }

    let scores: Vec<String> = (0..steps).map(|step| of(SCORES, step)).collect();
    graph.join(&scores, SCORES, 1);
    graph.outputs = vec![value_info(
        SCORES,
        FLOAT,
        &[rows as u64, steps as u64, TOKENS],
    )];
    graph
        .inputs
        .push(value_info(PLACES, INT64, &[steps as u64, 1]));
    graph
        .inputs
        .push(value_info(MASK, FLOAT, &[1, 1, 1, memory as u64]));
    for part in parts() {
        let kept = part.name("kept");
        graph.cut(&part.name("past"), &kept, part.along(), [steps, memory]);
        let mut all = vec![kept];
        all.extend((0..steps).map(|step| of(&part.made("attention"), step)));
        graph.join(&all, &part.name("next"), part.along());
        graph.inputs.push(part.info("past", rows, memory));
        graph.outputs.push(part.info("next", rows, memory));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: Sizes = Sizes {
        looked: 2,
        looks: 3,
        seen: 5,
        memory: 7,
        steps: 4,
    };

    fn model(ops: Vec<Op>, inputs: Vec<Vec<u8>>, output: &str) -> Vec<u8> {
        let made: HashSet<&str> = ops.iter().map(|op| op.outputs[0].as_str()).collect();
        let given = [TOKEN, "encoder_hidden_states", "pixel_values"];
        let weights = ops.iter().flat_map(|op| &op.inputs);
        let weights = weights
            .filter(|input| !made.contains(input.as_str()) && !given.contains(&input.as_str()))
            .map(|name| (name.clone(), Tensor::of(name.clone(), vec![1], &[1.0])))
            .collect();
        Graph {
            outputs: vec![value_info(output, FLOAT, &[1])],
            ops,
            weights,
            inputs,
            rest: Vec::new(),
        }
        .model()
    }

    /// The published names of the operations, without what they compute.
    fn decoder() -> Vec<u8> {
        let mut ops = Vec::new();
        let mut op = |kind: &str, inputs: &[&str], output: &str| {
            let inputs = inputs.iter().map(|input| (*input).to_owned()).collect();
            ops.push(Op::new(kind, inputs, output));
            output.to_owned()
        };
        let place = op(
            "Slice",
            &["all_places", TOKEN],
            "/decoder/bert/embeddings/Slice_output_0",
        );
        let words = op("Gather", &["words", TOKEN], "embedded");
        let places = op("Gather", &["where", &place], "placed");
        let mut last = op("Add", &[&words, &places], "start");
        for layer in 0..LAYERS {
            for kind in ["attention", "crossattention"] {
                let its = |step: &str| attention(layer, kind, step);
                let mut heads = |name: &str, of: &str, size: &str, turn: &str| {
                    let product = its(&format!("{name}/MatMul"));
                    let sum = its(&format!("{name}/Add"));
                    let weights = [format!("{product}_w"), format!("{sum}_b")];
                    op("MatMul", &[of, &weights[0]], &product);
                    op("Add", &[&weights[1], &product], &sum);
                    op("Reshape", &[&sum, "sizes"], &its(size));
                    op("Transpose", &[&its(size)], &its(turn))
                };
                let from = if kind == "attention" {
                    last.clone()
                } else {
                    "encoder_hidden_states".into()
                };
                let query = heads("query", &last, "Reshape", "Transpose");
                let key = heads("key", &from, "Reshape_1", "Transpose_2");
                let value = heads("value", &from, "Reshape_2", "Transpose_1");
                op("Mul", &[&query, "scale"], &its("Mul"));
                op("Mul", &[&key, "scale"], &its("Mul_1"));
                op("MatMul", &[&its("Mul"), &its("Mul_1")], &its("MatMul"));
                op("Add", &[&its("MatMul"), "all_seen"], &its("Add"));
                op("Softmax", &[&its("Add")], &its("Softmax"));
                op("MatMul", &[&its("Softmax"), &value], &its("MatMul_1"));
                op("Transpose", &[&its("MatMul_1")], &its("Transpose_3"));
                op(
                    "Reshape",
                    &[&its("Transpose_3"), "sizes"],
                    &its("Reshape_3"),
                );
                last = op("Add", &[&its("Reshape_3"), &last], &its("sum"));
            }
        }
        op("MatMul", &[&last, "vocabulary"], SCORES);
        let inputs = [(TOKEN, INT64), ("encoder_hidden_states", FLOAT)];
        let inputs = inputs.map(|(name, kind)| value_info(name, kind, &[1, 1]));
        model(ops, inputs.into(), SCORES)
    }

    fn encoder() -> Vec<u8> {
        let inputs = vec!["pixel_values".into(), "eye".into()];
        let ops = vec![Op::new("MatMul", inputs, "last_hidden_state")];
        let input = value_info("pixel_values", FLOAT, &[1]);
        model(ops, vec![input], "last_hidden_state")
    }

    /// Whether each operation finds what it takes, and the graph makes what it promises.
    fn complete(graph: &Graph, inputs: &[String], outputs: &[String]) {
        let mut there: HashSet<&String> = graph.weights.keys().chain(inputs).collect();
        for op in &graph.ops {
            for input in &op.inputs {
                assert!(there.contains(input), "{} takes {input}", op.outputs[0]);
            }
            for output in &op.outputs {
                assert!(there.insert(output), "{output} is made twice");
            }
        }
        for output in outputs {
            assert!(there.contains(output), "{output} is not made");
        }
        assert_eq!(
            (graph.inputs.len(), graph.outputs.len()),
            (inputs.len(), outputs.len())
        );
    }

    #[test]
    fn both_models_find_everything_they_take() {
        let [seeing, reading] = split(&encoder(), &decoder(), Numbers::Floats, SIZES)
            .unwrap()
            .map(|model| Graph::of(&model).unwrap());
        let pictures: Vec<String> = picture().collect();
        complete(&seeing, &["pixel_values".into()], &pictures);
        let looks = (0..SIZES.looks).flat_map(|run| picture().map(move |name| look(&name, run)));
        let past = memory(SIZES).map(|(past, _, _)| past);
        let inputs = [TOKEN, PLACES, MASK].map(str::to_owned);
        let inputs: Vec<String> = inputs.into_iter().chain(looks).chain(past).collect();
        let next = memory(SIZES).map(|(_, next, _)| next);
        let outputs: Vec<String> = [SCORES.to_owned()].into_iter().chain(next).collect();
        complete(&reading, &inputs, &outputs);
        // Each step but the first takes the best token of the one before.
        let chosen = reading.ops.iter().filter(|op| op.kind == "ArgMax").count();
        assert_eq!(chosen, SIZES.steps - 1);
    }

    #[test]
    fn the_memory_has_a_place_for_each_token_of_each_reading() {
        let sizes: Vec<_> = memory(SIZES).map(|(_, _, size)| size).collect();
        assert_eq!(sizes[..2], [[6, HEADS, WIDTH, 7], [6, HEADS, 7, WIDTH]]);
        assert_eq!(sizes.len(), 2 * LAYERS);
    }

    #[test]
    fn another_decoder_is_refused() {
        let other = encoder();
        assert!(split(&other, &other, Numbers::Floats, SIZES).is_err());
    }
}
