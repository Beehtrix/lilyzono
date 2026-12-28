//! Turns the 8-bit models of the page reader into ones a graphics card runs well.
//!
//! The detector and MangaOCR are published with 8-bit weights and dynamic quantization, which is
//! made for processors: on an RTX 4060 DirectML refuses the detector and runs MangaOCR slower than
//! an i7-13650HX does. Each of these
//!
//! ```text
//! DynamicQuantizeLinear(x) -> MatMulInteger/ConvInteger(x8, w8) -> Cast -> Mul(scale)
//! ```
//!
//! becomes `MatMul/Conv(x, w)` with `w = (w8 - zero point) * scale`, so the weights stay those that
//! were published and only the rounding of `x` to 8 bits goes away. The files to download stay
//! small. In 16-bit floats the card then needs about a third of the time it needs in 32.

use crate::onnx_edit::{graph, parse, put_bytes, put_int, varint, with_graph};
use half::f16;
use std::collections::{HashMap, HashSet};

pub(crate) const FLOAT: u64 = 1;
const UINT8: u64 = 2;
const INT8: u64 = 3;
pub(crate) const INT64: u64 = 7;
const FLOAT16: u64 = 10;

/// The numbers a graph works in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Numbers {
    /// As published, for the processor.
    Bytes,
    Floats,
    HalfFloats,
}

#[derive(Clone)]
pub(crate) struct Tensor {
    pub dims: Vec<u64>,
    pub kind: u64,
    pub name: String,
    /// Little-endian values, as in `raw_data`.
    pub data: Vec<u8>,
}

#[derive(Clone)]
pub(crate) struct Attribute {
    name: String,
    /// The value, when it is a tensor.
    tensor: Option<Tensor>,
    int: u64,
    body: Vec<u8>,
}

#[derive(Clone, Default)]
pub(crate) struct Op {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub name: String,
    pub kind: String,
    pub attributes: Vec<Attribute>,
    /// Fields such as the domain, copied as they are.
    rest: Vec<u8>,
}

fn text(bytes: &[u8]) -> Result<String, String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| "Invalid ONNX string".into())
}

impl Tensor {
    fn parse(bytes: &[u8]) -> Result<Tensor, String> {
        let mut tensor = Tensor {
            dims: Vec::new(),
            kind: 0,
            name: String::new(),
            data: Vec::new(),
        };
        for field in parse(bytes)? {
            let body = &bytes[field.body.0..field.body.1];
            let mut at = 0;
            match (field.number, field.wire) {
                (1, 0) => tensor.dims.push(varint(body, &mut at)?),
                (1, 2) => {
                    while at < body.len() {
                        tensor.dims.push(varint(body, &mut at)?);
                    }
                }
                (2, 0) => tensor.kind = varint(body, &mut at)?,
                // float_data, packed or one by one, has the bytes of raw_data.
                (4, 2 | 5) | (9, 2) => tensor.data.extend_from_slice(body),
                (5, 0 | 2) => {
                    // int32_data also holds the small integer types.
                    while at < body.len() {
                        let value = varint(body, &mut at)?;
                        match tensor.kind {
                            UINT8 | INT8 => tensor.data.push(value as u8),
                            _ => tensor.data.extend_from_slice(&(value as i32).to_le_bytes()),
                        }
                    }
                }
                (7, 0 | 2) => {
                    while at < body.len() {
                        let value = varint(body, &mut at)?;
                        tensor.data.extend_from_slice(&value.to_le_bytes());
                    }
                }
                (8, 2) => tensor.name = text(body)?,
                (12, _) => {} // doc_string
                // data_location: inside this file.
                (14, 0) if body == [0] => {}
                (number, _) => return Err(format!("Unsupported ONNX tensor field {number}")),
            }
        }
        Ok(tensor)
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data.len() + 64);
        for &dim in &self.dims {
            put_int(&mut out, 1, dim);
        }
        put_int(&mut out, 2, self.kind);
        put_bytes(&mut out, 8, self.name.as_bytes());
        put_bytes(&mut out, 9, &self.data);
        out
    }

    fn floats(&self) -> Result<Vec<f32>, String> {
        match self.kind {
            FLOAT => Ok(self
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect()),
            UINT8 => Ok(self.data.iter().map(|&b| f32::from(b)).collect()),
            INT8 => Ok(self.data.iter().map(|&b| f32::from(b as i8)).collect()),
            kind => Err(format!("ONNX tensor {} has type {kind}", self.name)),
        }
    }

    pub fn of(name: String, dims: Vec<u64>, values: &[f32]) -> Tensor {
        Tensor {
            dims,
            kind: FLOAT,
            name,
            data: values.iter().flat_map(|v| v.to_le_bytes()).collect(),
        }
    }

    /// Numbers past the range of 16 bits, such as the -3.4e38 of an attention mask, become its ends.
    fn halve(&mut self) -> Result<(), String> {
        if self.kind == FLOAT {
            let most = f16::MAX.to_f32();
            self.data = self
                .floats()?
                .into_iter()
                .flat_map(|v| f16::from_f32(v.clamp(-most, most)).to_le_bytes())
                .collect();
            self.kind = FLOAT16;
        }
        Ok(())
    }
}

impl Op {
    pub fn new(kind: &str, inputs: Vec<String>, output: &str) -> Op {
        Op {
            inputs,
            outputs: vec![output.into()],
            name: format!("{output}_{kind}"),
            kind: kind.into(),
            ..Op::default()
        }
    }

    fn parse(bytes: &[u8]) -> Result<Op, String> {
        let mut op = Op::default();
        for field in parse(bytes)? {
            let body = &bytes[field.body.0..field.body.1];
            match field.number {
                1 => op.inputs.push(text(body)?),
                2 => op.outputs.push(text(body)?),
                3 => op.name = text(body)?,
                4 => op.kind = text(body)?,
                5 => op.attributes.push(Attribute::parse(body)?),
                _ => op
                    .rest
                    .extend_from_slice(&bytes[field.whole.0..field.whole.1]),
            }
        }
        Ok(op)
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for input in &self.inputs {
            put_bytes(&mut out, 1, input.as_bytes());
        }
        for output in &self.outputs {
            put_bytes(&mut out, 2, output.as_bytes());
        }
        put_bytes(&mut out, 3, self.name.as_bytes());
        put_bytes(&mut out, 4, self.kind.as_bytes());
        for attribute in &self.attributes {
            put_bytes(&mut out, 5, &attribute.bytes());
        }
        out.extend_from_slice(&self.rest);
        out
    }

    fn output(&self) -> &str {
        self.outputs.first().map_or("", String::as_str)
    }
}

impl Attribute {
    fn parse(bytes: &[u8]) -> Result<Attribute, String> {
        let mut attribute = Attribute {
            name: String::new(),
            tensor: None,
            int: 0,
            body: bytes.to_vec(),
        };
        for field in parse(bytes)? {
            let body = &bytes[field.body.0..field.body.1];
            match field.number {
                1 => attribute.name = text(body)?,
                3 => attribute.int = varint(body, &mut 0)?,
                5 => attribute.tensor = Some(Tensor::parse(body)?),
                _ => {}
            }
        }
        Ok(attribute)
    }

    pub fn int(name: &str, value: u64) -> Attribute {
        let mut body = Vec::new();
        put_bytes(&mut body, 1, name.as_bytes());
        put_int(&mut body, 3, value);
        put_int(&mut body, 20, 2);
        Attribute {
            name: name.into(),
            tensor: None,
            int: value,
            body,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let Some(tensor) = &self.tensor else {
            return self.body.clone();
        };
        let mut out = Vec::new();
        put_bytes(&mut out, 1, self.name.as_bytes());
        put_bytes(&mut out, 5, &tensor.bytes());
        put_int(&mut out, 20, 4);
        out
    }
}

/// ValueInfoProto of a tensor.
pub(crate) fn value_info(name: &str, kind: u64, dims: &[u64]) -> Vec<u8> {
    let (mut shape, mut tensor, mut of, mut out) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for &dim in dims {
        let mut body = Vec::new();
        put_int(&mut body, 1, dim);
        put_bytes(&mut shape, 1, &body);
    }
    put_int(&mut tensor, 1, kind);
    put_bytes(&mut tensor, 2, &shape);
    put_bytes(&mut of, 1, &tensor);
    put_bytes(&mut out, 1, name.as_bytes());
    put_bytes(&mut out, 2, &of);
    out
}

fn value_name(bytes: &[u8]) -> Result<String, String> {
    let field = parse(bytes)?.into_iter().find(|f| f.number == 1);
    let field = field.ok_or("ONNX value has no name")?;
    text(&bytes[field.body.0..field.body.1])
}

/// The same ValueInfoProto with FLOAT turned into FLOAT16.
fn halved_info(bytes: &[u8]) -> Result<Vec<u8>, String> {
    // ValueInfoProto.type (2) -> TypeProto.tensor_type (1) -> Tensor.elem_type (1)
    fn inside(bytes: &[u8], path: &[u64]) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        for field in parse(bytes)? {
            let body = &bytes[field.body.0..field.body.1];
            match path {
                [number, rest @ ..] if field.number == *number && field.wire == 2 => {
                    put_bytes(&mut out, *number, &inside(body, rest)?);
                }
                [] if field.number == 1 && varint(body, &mut 0)? == FLOAT => {
                    put_int(&mut out, 1, FLOAT16);
                }
                _ => out.extend_from_slice(&bytes[field.whole.0..field.whole.1]),
            }
        }
        Ok(out)
    }
    inside(bytes, &[2, 1])
}

pub(crate) struct Graph {
    pub ops: Vec<Op>,
    pub weights: HashMap<String, Tensor>,
    pub inputs: Vec<Vec<u8>>,
    pub outputs: Vec<Vec<u8>>,
    pub rest: Vec<u8>,
}

impl Graph {
    #[cfg(test)]
    pub fn model(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_int(&mut out, 1, 8);
        put_bytes(&mut out, 7, &self.bytes());
        out
    }

    pub fn of(model: &[u8]) -> Result<Graph, String> {
        let (_, whole) = graph(model)?;
        Graph::parse(&model[whole.body.0..whole.body.1])
    }

    /// Where the operation stands that makes this value.
    pub fn at(&self, value: &str) -> Result<usize, String> {
        let found = self.ops.iter().position(|op| op.output() == value);
        found.ok_or_else(|| format!("The model has no {value}"))
    }

    pub fn op(&self, value: &str) -> Result<&Op, String> {
        Ok(&self.ops[self.at(value)?])
    }

    /// Whatever takes `old` takes `new`.
    pub fn replace(&mut self, old: &str, new: &str) {
        for op in &mut self.ops {
            for input in op.inputs.iter_mut().filter(|input| *input == old) {
                *input = new.into();
            }
        }
    }

    fn parse(bytes: &[u8]) -> Result<Graph, String> {
        let mut graph = Graph {
            ops: Vec::new(),
            weights: HashMap::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            rest: Vec::new(),
        };
        for field in parse(bytes)? {
            let body = &bytes[field.body.0..field.body.1];
            match field.number {
                1 => graph.ops.push(Op::parse(body)?),
                5 => {
                    let tensor = Tensor::parse(body)?;
                    graph.weights.insert(tensor.name.clone(), tensor);
                }
                11 => graph.inputs.push(body.to_vec()),
                12 => graph.outputs.push(body.to_vec()),
                // The types noted for the values between no longer fit.
                13 => {}
                _ => graph
                    .rest
                    .extend_from_slice(&bytes[field.whole.0..field.whole.1]),
            }
        }
        Ok(graph)
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for op in &self.ops {
            put_bytes(&mut out, 1, &op.bytes());
        }
        out.extend_from_slice(&self.rest);
        // In a fixed order, so that the same file always gives the same bytes.
        let mut weights: Vec<&Tensor> = self.weights.values().collect();
        weights.sort_by(|a, b| a.name.cmp(&b.name));
        for tensor in weights {
            put_bytes(&mut out, 5, &tensor.bytes());
        }
        for input in &self.inputs {
            put_bytes(&mut out, 11, input);
        }
        for output in &self.outputs {
            put_bytes(&mut out, 12, output);
        }
        out
    }

    /// What a value is when the graph holds it as it is.
    fn constant(&self, producers: &HashMap<String, usize>, name: &str) -> Option<&Tensor> {
        self.weights.get(name).or_else(|| {
            let op = &self.ops[*producers.get(name)?];
            (op.kind == "Constant").then(|| op.attributes.first()?.tensor.as_ref())?
        })
    }

    fn producers(&self) -> HashMap<String, usize> {
        self.ops
            .iter()
            .enumerate()
            .flat_map(|(index, op)| op.outputs.iter().map(move |name| (name.clone(), index)))
            .collect()
    }

    pub fn work_in(&mut self, numbers: Numbers) -> Result<(), String> {
        if numbers != Numbers::Bytes {
            return self.unquantized();
        }
        if multiplies_signed_bytes() {
            self.signed();
        }
        Ok(())
    }

    /// Matrices from -128 to 127 in place of 0 to 255, with their zero points moved along: the
    /// same products. Convolutions stay, for which ONNX Runtime then takes a path 5 times slower.
    fn signed(&mut self) {
        for op in &mut self.ops {
            // The numbers, the matrix, and the zero points of both.
            let (true, [_, matrix, _, zero]) = (op.kind == "MatMulInteger", &mut op.inputs[..])
            else {
                continue;
            };
            let bytes = |name: &str| self.weights.get(name).is_some_and(|w| w.kind == UINT8);
            if !bytes(matrix) || !bytes(zero) {
                continue;
            }
            for name in [matrix, zero] {
                let new = format!("{name}_signed");
                if !self.weights.contains_key(&new) {
                    let mut moved = self.weights[name].clone();
                    moved.name.clone_from(&new);
                    moved.kind = INT8;
                    moved.data.iter_mut().for_each(|byte| *byte ^= 0x80);
                    self.weights.insert(new.clone(), moved);
                }
                *name = new;
            }
        }
    }

    fn unquantized(&mut self) -> Result<(), String> {
        let producers = self.producers();
        let mut users: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, op) in self.ops.iter().enumerate() {
            for input in &op.inputs {
                users.entry(input).or_default().push(index);
            }
        }
        let user = |name: &str, kind: &str| match users.get(name).map(Vec::as_slice) {
            Some(&[index]) if self.ops[index].kind == kind => Ok(index),
            _ => Err(format!("{name} does not go to one {kind}")),
        };
        let constant = |name: &str| self.constant(&producers, name);
        let known = |name: &str| constant(name).ok_or(format!("ONNX value {name} is not constant"));
        // (w8 - zero point) * scale. A list of scales goes with the first dimension of a
        // convolution's weights and the last of a matrix.
        let float = |name: &str, zero: Option<&String>, scale: &str, first: bool| {
            let stored = known(name)?;
            let mut values = stored.floats()?;
            let zeros = zero.map_or(Ok(vec![0.0]), |zero| known(zero)?.floats())?;
            let scales = known(scale)?.floats()?;
            let along = if first {
                stored.dims.first()
            } else {
                stored.dims.last()
            };
            let along = along.copied().unwrap_or(1).max(1) as usize;
            let block = if first { values.len() / along } else { 1 };
            for list in [&zeros, &scales] {
                if list.len() != 1 && list.len() != along {
                    return Err(format!("{name} has {} scales", list.len()));
                }
            }
            for (i, value) in values.iter_mut().enumerate() {
                let at = i / block.max(1) % along;
                let of = |list: &[f32]| list[if list.len() == 1 { 0 } else { at }];
                *value = (*value - of(&zeros)) * of(&scales);
            }
            Ok::<Tensor, String>(Tensor::of(
                format!("{name}_float"),
                stored.dims.clone(),
                &values,
            ))
        };

        let mut gone = HashSet::new();
        let mut alias: HashMap<String, String> = HashMap::new();
        let mut replaced: Vec<(usize, Op)> = Vec::new();
        let mut added = Vec::new();
        for (index, op) in self.ops.iter().enumerate() {
            match op.kind.as_str() {
                "DynamicQuantizeLinear" => {
                    alias.insert(op.output().into(), op.inputs[0].clone());
                    gone.insert(index);
                }
                "DequantizeLinear" => {
                    // Of a table of weights, or of rows looked up in one.
                    let looked_up = producers
                        .get(&op.inputs[0])
                        .filter(|&&at| self.ops[at].kind == "Gather");
                    let table = looked_up.map_or(&op.inputs[0], |&at| &self.ops[at].inputs[0]);
                    let weights = float(table, op.inputs.get(2), &op.inputs[1], false)?;
                    if let Some(&at) = looked_up {
                        let mut gather = self.ops[at].clone();
                        gather.inputs[0] = weights.name.clone();
                        alias.insert(op.output().into(), gather.output().into());
                        replaced.push((at, gather));
                    } else {
                        alias.insert(op.output().into(), weights.name.clone());
                    }
                    added.push(weights);
                    gone.insert(index);
                }
                "MatMulInteger" | "ConvInteger" => {
                    let cast = user(op.output(), "Cast")?;
                    let scaled = user(self.ops[cast].output(), "Mul")?;
                    let by = self.ops[scaled]
                        .inputs
                        .iter()
                        .find(|name| *name != self.ops[cast].output())
                        .and_then(|name| producers.get(name))
                        .filter(|&&at| self.ops[at].kind == "Mul")
                        .ok_or(format!("{} has no scale", op.name))?;
                    // None when both sides are computed, as in attention.
                    let scale = self.ops[*by]
                        .inputs
                        .iter()
                        .find(|name| constant(name).is_some());
                    let first = op.kind == "ConvInteger";
                    let mut inputs = Vec::new();
                    for (value, zero) in [(0, 2), (1, 3)] {
                        let name = &op.inputs[value];
                        inputs.push(if constant(name).is_some() {
                            let scale =
                                scale.ok_or(format!("{} has no scale of its weights", op.name))?;
                            let weights = float(name, op.inputs.get(zero), scale, first)?;
                            added.push(weights);
                            format!("{name}_float")
                        } else {
                            name.clone()
                        });
                    }
                    let kind = if first { "Conv" } else { "MatMul" };
                    let mut plain = Op::new(kind, inputs, self.ops[scaled].output());
                    plain.attributes = op.attributes.clone();
                    replaced.push((scaled, plain));
                    // The scales themselves stop being used and are pruned.
                    gone.extend([index, cast]);
                }
                _ => {}
            }
        }
        for (at, op) in replaced {
            self.ops[at] = op;
        }
        for tensor in added {
            self.weights.insert(tensor.name.clone(), tensor);
        }
        let mut index = 0;
        self.ops.retain(|_| {
            index += 1;
            !gone.contains(&(index - 1))
        });
        for op in &mut self.ops {
            for input in &mut op.inputs {
                if let Some(name) = alias.get(input) {
                    input.clone_from(name);
                }
            }
        }
        Ok(())
    }

    fn halved(&mut self) -> Result<(), String> {
        // Resize takes its scales in 32 bits only.
        let stay: HashSet<String> = self
            .ops
            .iter()
            .filter(|op| op.kind == "Resize")
            .flat_map(|op| op.inputs.iter().skip(1).cloned())
            .collect();
        for tensor in self.weights.values_mut() {
            if !stay.contains(&tensor.name) {
                tensor.halve()?;
            }
        }
        for op in &mut self.ops {
            let kept = op.outputs.iter().any(|name| stay.contains(name));
            for attribute in &mut op.attributes {
                if let Some(tensor) = attribute.tensor.as_mut().filter(|_| !kept) {
                    tensor.halve()?;
                }
                if op.kind == "Cast" && attribute.name == "to" && attribute.int == FLOAT {
                    *attribute = Attribute::int("to", FLOAT16);
                }
            }
        }
        for info in self.inputs.iter_mut().chain(&mut self.outputs) {
            *info = halved_info(info)?;
        }
        Ok(())
    }

    /// Leaves out what the outputs do not need.
    fn prune(&mut self) -> Result<(), String> {
        let producers = self.producers();
        let mut wanted = Vec::new();
        for output in &self.outputs {
            wanted.push(value_name(output)?);
        }
        let mut used = HashSet::new();
        let mut needed = HashSet::new();
        while let Some(name) = wanted.pop() {
            if let Some(&at) = producers.get(&name)
                && needed.insert(at)
            {
                wanted.extend(self.ops[at].inputs.iter().cloned());
            }
            used.insert(name);
        }
        let mut index = 0;
        self.ops.retain(|_| {
            index += 1;
            needed.contains(&(index - 1))
        });
        self.weights.retain(|name, _| used.contains(name));
        let mut inputs = Vec::new();
        for input in std::mem::take(&mut self.inputs) {
            if used.contains(&value_name(&input)?) {
                inputs.push(input);
            }
        }
        self.inputs = inputs;
        Ok(())
    }

    /// `model` with this graph in place of its own, once nothing in it works in 8 bits.
    pub fn finish(mut self, model: &[u8], numbers: Numbers) -> Result<Vec<u8>, String> {
        let (fields, whole) = graph(model)?;
        if numbers == Numbers::HalfFloats {
            self.halved()?;
        }
        for op in self.ops.iter_mut().filter(|op| op.kind == "Reshape") {
            // DirectML answers E_INVALIDARG for a size of -1 with it. No size here is 0.
            op.attributes
                .retain(|attribute| attribute.name != "allowzero");
        }
        self.prune()?;
        Ok(with_graph(model, &fields, whole, &self.bytes()))
    }
}

/// Whether the processor has the instruction for products of unsigned and signed bytes. Without it
/// ONNX Runtime adds them up in 16 bits, which is too few for matrices that use all of theirs.
fn multiplies_signed_bytes() -> bool {
    #[cfg(target_arch = "x86_64")]
    return is_x86_feature_detected!("avxvnni") || is_x86_feature_detected!("avx512vnni");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

/// The model in `numbers`. With `outputs` it ends at these values instead, given with their
/// dimensions, and what only the old outputs needed is left out.
pub fn rewrite(
    model: &[u8],
    outputs: Option<&[(&str, &[u64])]>,
    numbers: Numbers,
) -> Result<Vec<u8>, String> {
    let mut graph = Graph::of(model)?;
    if let Some(outputs) = outputs {
        graph.outputs = outputs
            .iter()
            .map(|(name, dims)| value_info(name, FLOAT, dims))
            .collect();
    }
    graph.work_in(numbers)?;
    graph.finish(model, numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(kind: &str, inputs: &[&str], output: &str) -> Op {
        Op::new(kind, inputs.iter().map(|s| (*s).into()).collect(), output)
    }

    /// x -> quantized -> matrix product -> scaled -> y, and a value only z needs.
    fn model() -> Vec<u8> {
        let mut quantize = op("DynamicQuantizeLinear", &["x"], "x8");
        quantize.outputs.extend(["x_scale".into(), "x_zero".into()]);
        let mut cast = op("Cast", &["product"], "cast");
        cast.attributes.push(Attribute::int("to", FLOAT));
        let mut reshape = op("Reshape", &["scaled", "shape"], "y");
        reshape.attributes.push(Attribute::int("allowzero", 1));
        let ops = vec![
            quantize,
            op(
                "MatMulInteger",
                &["x8", "w8", "x_zero", "w_zero"],
                "product",
            ),
            cast,
            op("Mul", &["x_scale", "w_scale"], "scale"),
            op("Mul", &["cast", "scale"], "scaled"),
            reshape,
            op("Sqrt", &["y"], "z"),
        ];
        let weight = |name: &str, kind, dims: &[u64], data: Vec<u8>| Tensor {
            dims: dims.into(),
            kind,
            name: name.into(),
            data,
        };
        let shape = [1_i64, 1, 2].iter().flat_map(|v| v.to_le_bytes()).collect();
        let weights = [
            weight("w8", UINT8, &[2, 2], vec![130, 126, 128, 129]),
            weight("w_zero", UINT8, &[], vec![128]),
            Tensor::of("w_scale".into(), vec![2], &[0.5, 0.25]),
            weight("shape", INT64, &[3], shape),
        ];
        let graph = Graph {
            ops,
            weights: weights.map(|t| (t.name.clone(), t)).into(),
            inputs: vec![value_info("x", FLOAT, &[1, 1, 2])],
            outputs: vec![value_info("z", FLOAT, &[1, 1, 2])],
            rest: Vec::new(),
        };
        graph.model()
    }

    fn rewritten(outputs: Option<&[(&str, &[u64])]>, numbers: Numbers) -> Graph {
        let bytes = rewrite(&model(), outputs, numbers).unwrap();
        let (_, whole) = graph(&bytes).unwrap();
        Graph::parse(&bytes[whole.body.0..whole.body.1]).unwrap()
    }

    fn kinds(graph: &Graph) -> Vec<&str> {
        graph.ops.iter().map(|op| op.kind.as_str()).collect()
    }

    #[test]
    fn quantized_products_become_plain_ones_with_the_published_weights() {
        let graph = rewritten(None, Numbers::Floats);
        assert_eq!(kinds(&graph), ["MatMul", "Reshape", "Sqrt"]);
        assert_eq!(graph.ops[0].inputs, ["x", "w8_float"]);
        // A scale for each column.
        let weights = graph.weights["w8_float"].floats().unwrap();
        assert_eq!(weights, [1.0, -0.5, 0.0, 0.25]);
        assert!(graph.ops[1].attributes.is_empty(), "allowzero stays out");
        assert_eq!(graph.weights.len(), 2);
    }

    #[test]
    fn halves_cover_inputs_weights_and_outputs() {
        let graph = rewritten(None, Numbers::HalfFloats);
        assert_eq!(graph.weights["w8_float"].kind, FLOAT16);
        assert_eq!(graph.weights["shape"].kind, INT64);
        assert_eq!(graph.inputs, [value_info("x", FLOAT16, &[1, 1, 2])]);
        assert_eq!(graph.outputs, [value_info("z", FLOAT16, &[1, 1, 2])]);
        let mut mask = Tensor::of("mask".into(), vec![1], &[f32::MIN]);
        mask.halve().unwrap();
        assert_eq!(mask.data, f16::MIN.to_le_bytes());
    }

    #[test]
    fn the_graph_ends_early() {
        let graph = rewritten(Some(&[("y", &[1, 1, 2])]), Numbers::Bytes);
        assert_eq!(kinds(&graph).last(), Some(&"Reshape"));
    }

    #[test]
    fn signed_matrices_give_the_same_products() {
        let mut graph = Graph::of(&model()).unwrap();
        let old = graph.weights.clone();
        graph.signed();
        let product = graph.ops.iter().find(|op| op.kind == "MatMulInteger");
        let [_, matrix, _, zero] = &product.unwrap().inputs[..] else {
            panic!("no zero points");
        };
        let less = |graph: &HashMap<String, Tensor>, matrix: &str, zero: &str| {
            let zero = graph[zero].floats().unwrap()[0];
            let values = graph[matrix].floats().unwrap().into_iter();
            values.map(|v| v - zero).collect::<Vec<f32>>()
        };
        assert_eq!(graph.weights[matrix].kind, INT8);
        assert_eq!(
            less(&graph.weights, matrix, zero),
            less(
                &old,
                matrix.trim_end_matches("_signed"),
                zero.trim_end_matches("_signed")
            )
        );
    }
}
