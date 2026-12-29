//! The stock spotters' Kaldi nnet3 files, run frame by frame. Only what
//! their activation and command models use: a chain of affine (float or
//! Q16), causal depthwise convolution, scale, bias, ReLU, hard swish and
//! softmax components, which may end in heads whose outputs are appended.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow, bail, ensure};

enum Layer {
    Affine {
        /// `[out][input]`.
        w: Vec<f32>,
        b: Vec<f32>,
    },
    /// Each channel convolved with its own kernel over the last `k` frames.
    Conv {
        /// `[k][channels]`, oldest frame first.
        w: Vec<f32>,
        b: Vec<f32>,
        k: usize,
        history: Vec<f32>,
        head: usize,
    },
    Bias(Vec<f32>),
    Scale(Vec<f32>),
    Relu,
    HardSwish,
    Softmax,
}

pub struct Nnet {
    layers: Vec<Layer>,
    /// Run on the output of `layers`, their outputs appended in order.
    heads: Vec<Vec<Layer>>,
    /// Values of a frame.
    pub input: usize,
}

impl Nnet {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader { b: bytes, p: 0 };
        ensure!(bytes.starts_with(b"\0B"), "not a binary nnet3");
        r.p = 2;
        ensure!(r.token()? == "<Nnet3>", "not an nnet3");
        let start = r.p;
        let end = find(bytes, b"<NumComponents>").context("no <NumComponents>")?;
        let config = std::str::from_utf8(&bytes[start..end])?;
        r.p = end;
        r.token()?;
        let n = r.int()?;
        let mut components = HashMap::new();
        for _ in 0..n {
            ensure!(r.token()? == "<ComponentName>", "bad component at {}", r.p);
            let name = r.token()?.to_owned();
            let kind = r.token()?.trim_matches(['<', '>']).to_owned();
            components.insert(name, (kind.clone(), r.fields(&kind)?));
        }
        let (trunk, heads, input) = graph(config)?;
        let mut build = |names: Vec<String>, mut dim: usize| -> Result<(Vec<Layer>, usize)> {
            let mut layers = Vec::with_capacity(names.len());
            for name in names {
                let (kind, fields) = components
                    .remove(&name)
                    .with_context(|| format!("no component {name}"))?;
                let layer = layer(&kind, fields).with_context(|| format!("{name} ({kind})"))?;
                dim = check(&layer, dim).with_context(|| format!("{name}: dimensions"))?;
                layers.push(layer);
            }
            Ok((layers, dim))
        };
        let (layers, dim) = build(trunk, input)?;
        let heads = heads
            .into_iter()
            .map(|head| build(head, dim).map(|(layers, _)| layers))
            .collect::<Result<_>>()?;
        Ok(Self {
            layers,
            heads,
            input,
        })
    }

    /// A net that passes its input through, for tests.
    #[cfg(test)]
    pub fn identity(input: usize) -> Self {
        Self {
            layers: Vec::new(),
            heads: Vec::new(),
            input,
        }
    }

    /// The outputs for the next frames; convolutions remember the frames
    /// before them.
    pub fn run(&mut self, frames: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
        let xs = run(&mut self.layers, frames);
        if self.heads.is_empty() {
            return xs;
        }
        let outs: Vec<_> = self
            .heads
            .iter_mut()
            .map(|head| run(head, xs.clone()))
            .collect();
        (0..xs.len())
            .map(|t| outs.iter().flat_map(|o| o[t].iter().copied()).collect())
            .collect()
    }

    pub fn reset(&mut self) {
        for layer in self
            .layers
            .iter_mut()
            .chain(self.heads.iter_mut().flatten())
        {
            if let Layer::Conv { history, .. } = layer {
                history.fill(0.0);
            }
        }
    }
}

fn run(layers: &mut [Layer], frames: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
    layers.iter_mut().fold(frames, |xs, layer| layer.run(xs))
}

impl Layer {
    fn run(&mut self, xs: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
        match self {
            Self::Affine { w, b } => affine(w, b, &xs),
            Self::Conv {
                w,
                b,
                k,
                history,
                head,
            } => {
                let c = b.len();
                let convolve = |x: &Vec<f32>| {
                    history[*head * c..][..c].copy_from_slice(x);
                    *head = (*head + 1) % *k;
                    let mut y = b.clone();
                    for (i, taps) in w.chunks_exact(c).enumerate() {
                        let past = &history[(*head + i) % *k * c..][..c];
                        for ((y, t), p) in y.iter_mut().zip(taps).zip(past) {
                            *y += t * p;
                        }
                    }
                    y
                };
                xs.iter().map(convolve).collect()
            }
            Self::Bias(b) => each(xs, |x| x.iter_mut().zip(&*b).for_each(|(x, b)| *x += b)),
            Self::Scale(s) => each(xs, |x| x.iter_mut().zip(&*s).for_each(|(x, s)| *x *= s)),
            Self::Relu => each(xs, |x| x.iter_mut().for_each(|v| *v = v.max(0.0))),
            Self::HardSwish => each(xs, |x| {
                x.iter_mut()
                    .for_each(|v| *v *= (*v + 3.0).clamp(0.0, 6.0) / 6.0);
            }),
            Self::Softmax => each(xs, |x| {
                let max = x.iter().copied().fold(f32::MIN, f32::max);
                x.iter_mut().for_each(|v| *v = (*v - max).exp());
                let sum: f32 = x.iter().sum();
                x.iter_mut().for_each(|v| *v /= sum);
            }),
        }
    }
}

/// Each weight is read once for all frames: the weights do not fit the
/// speaker's cache, so this is most of the cost.
fn affine(w: &[f32], b: &[f32], xs: &[Vec<f32>]) -> Vec<Vec<f32>> {
    let mut ys = vec![b.to_vec(); xs.len()];
    let inputs = w.len() / b.len();
    for (o, row) in w.chunks_exact(inputs).enumerate() {
        for (y, x) in ys.iter_mut().zip(xs) {
            y[o] += dot(row, x);
        }
    }
    ys
}

fn each(mut xs: Vec<Vec<f32>>, f: impl Fn(&mut Vec<f32>)) -> Vec<Vec<f32>> {
    xs.iter_mut().for_each(f);
    xs
}

/// Sixteen lanes so that the sum vectorizes into independent chains.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0f32; 16];
    let (ac, ar) = a.as_chunks::<16>();
    let (bc, br) = b.as_chunks::<16>();
    for (x, y) in ac.iter().zip(bc) {
        for i in 0..16 {
            acc[i] += x[i] * y[i];
        }
    }
    acc.iter().sum::<f32>() + ar.iter().zip(br).map(|(x, y)| x * y).sum::<f32>()
}

/// The lines of a config: its nodes with their component and source.
#[derive(Default)]
struct Graph<'a> {
    nodes: HashMap<&'a str, (Option<&'a str>, &'a str)>,
    /// Its name and dimension.
    input: Option<(&'a str, &'a str)>,
    output: Option<&'a str>,
}

impl<'a> Graph<'a> {
    fn parse(config: &'a str) -> Result<Self> {
        let mut graph = Self::default();
        for line in config.lines() {
            let mut words = line.split_whitespace();
            let Some(kind) = words.next() else { continue };
            let attrs: HashMap<&str, &str> = words.filter_map(|w| w.split_once('=')).collect();
            let attr = |key: &str| attrs.get(key).copied();
            // `input=` may hold spaces: take the rest of the line after it.
            let source = line.split_once(" input=").map(|(_, rest)| {
                let end = rest.find(" objective=").unwrap_or(rest.len());
                rest[..end].trim()
            });
            match kind {
                "input-node" => graph.input = attr("name").zip(attr("dim")),
                "output-node" => graph.output = source,
                "component-node" => {
                    let name = attr("name").context("node without name")?;
                    let source = source.context("node without input")?;
                    graph.nodes.insert(name, (attr("component"), source));
                }
                _ => bail!("unsupported config line: {line}"),
            }
        }
        Ok(graph)
    }
}

/// The components from the input to the output, in order: the trunk, then
/// the heads of an `Append` output, which share all of the trunk. A
/// `MultichannelAttention(scores, values)` over one channel passes the
/// values on unchanged.
fn graph(config: &str) -> Result<(Vec<String>, Vec<Vec<String>>, usize)> {
    let graph = Graph::parse(config)?;
    let (name, dim) = graph.input.context("no input node")?;
    let output = graph.output.context("no output node")?;
    let appended = output.strip_prefix("Append(");
    let ends: Vec<&str> = match appended.and_then(|a| a.strip_suffix(')')) {
        Some(args) => args.split(',').map(str::trim).collect(),
        None => vec![output],
    };
    let mut branches = ends
        .into_iter()
        .map(|end| branch(&graph.nodes, name, end))
        .collect::<Result<Vec<_>>>()?;
    if branches.len() == 1 {
        return Ok((branches.remove(0), Vec::new(), dim.parse()?));
    }
    let shared = (0..branches[0].len())
        .take_while(|&i| branches.iter().all(|b| b.get(i) == branches[0].get(i)))
        .count();
    let trunk = branches[0][..shared].to_vec();
    let heads = branches.iter_mut().map(|b| b.split_off(shared)).collect();
    Ok((trunk, heads, dim.parse()?))
}

/// The components from the input node `input` to the node `end`.
fn branch(
    nodes: &HashMap<&str, (Option<&str>, &str)>,
    input: &str,
    end: &str,
) -> Result<Vec<String>> {
    let mut at = end;
    let mut chain = Vec::new();
    while at != input {
        if let Some(args) = at
            .strip_prefix("MultichannelAttention(")
            .and_then(|a| a.strip_suffix(')'))
        {
            let (_, values) = args.split_once(',').context("bad MultichannelAttention")?;
            at = values.trim();
            continue;
        }
        let (component, source) = nodes.get(at).with_context(|| format!("no node {at}"))?;
        chain.push(component.context("node without component")?.to_owned());
        at = source;
        ensure!(chain.len() <= nodes.len(), "a cycle at {at}");
    }
    chain.reverse();
    Ok(chain)
}

fn layer(kind: &str, mut f: HashMap<String, Value>) -> Result<Layer> {
    let mut take = |k: &str| f.remove(k).with_context(|| format!("no <{k}>"));
    let scale = if kind.starts_with("Q16") {
        take("S")?.float()?
    } else {
        1.0
    };
    Ok(match kind {
        "FixedAffineComponent" | "Q16FixedAffineComponent" => {
            let (_, cols, w) = take("LinearParams")?.matrix(scale)?;
            let b = take("BiasParams")?.vector()?;
            ensure!(w.len() == b.len() * cols, "weights and bias differ");
            Layer::Affine { w, b }
        }
        "GroupConvCorouComponent" | "Q16GroupConvCorouComponent" => {
            let (rows, k, w) = take("LinearParams")?.matrix(scale)?;
            let b = take("BiasParams")?.vector()?;
            ensure!(rows == b.len() && k > 0, "weights and bias differ");
            let mut t = vec![0f32; w.len()];
            for (c, taps) in w.chunks_exact(k).enumerate() {
                for (i, v) in taps.iter().enumerate() {
                    t[i * rows + c] = *v;
                }
            }
            Layer::Conv {
                w: t,
                k,
                history: vec![0.0; rows * k],
                head: 0,
                b,
            }
        }
        "FixedBiasComponent" => Layer::Bias(take("Bias")?.vector()?),
        "FixedScaleComponent" => Layer::Scale(take("Scales")?.vector()?),
        "RectifiedLinearComponent" => Layer::Relu,
        "hardswish" => Layer::HardSwish,
        "SoftmaxComponent" => Layer::Softmax,
        _ => bail!("unsupported component"),
    })
}

/// The output dimension of `layer` fed `dim` values.
fn check(layer: &Layer, dim: usize) -> Result<usize> {
    let (want, out) = match layer {
        Layer::Affine { w, b } => (w.len() / b.len(), b.len()),
        Layer::Conv { b, .. } | Layer::Bias(b) | Layer::Scale(b) => (b.len(), b.len()),
        Layer::Relu | Layer::HardSwish | Layer::Softmax => (dim, dim),
    };
    ensure!(want == dim, "takes {want}, given {dim}");
    Ok(out)
}

enum Value {
    Matrix(usize, usize, Vec<f32>),
    Q16Matrix(usize, usize, Vec<i16>),
    Vector(Vec<f32>),
    Raw(Vec<u8>),
    Other,
}

impl Value {
    fn float(self) -> Result<f32> {
        match self {
            Value::Raw(b) if b.len() == 4 => {
                Ok(f32::from_le_bytes(b.try_into().unwrap_or_default()))
            }
            _ => bail!("not a float"),
        }
    }

    fn vector(self) -> Result<Vec<f32>> {
        match self {
            Value::Vector(v) => Ok(v),
            _ => bail!("not a float vector"),
        }
    }

    fn matrix(self, scale: f32) -> Result<(usize, usize, Vec<f32>)> {
        match self {
            Value::Matrix(r, c, m) => Ok((r, c, m)),
            Value::Q16Matrix(r, c, m) => {
                Ok((r, c, m.into_iter().map(|v| f32::from(v) * scale).collect()))
            }
            _ => bail!("not a matrix"),
        }
    }
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn skip_space(&mut self) {
        while self.b.get(self.p).is_some_and(|c| b" \n\t".contains(c)) {
            self.p += 1;
        }
    }

    fn token(&mut self) -> Result<&'a str> {
        self.skip_space();
        let start = self.p;
        while self.b.get(self.p).is_some_and(|c| !b" \n\t".contains(c)) {
            self.p += 1;
        }
        std::str::from_utf8(&self.b[start..self.p]).map_err(|_| anyhow!("binary at {start}"))
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let s = self.b.get(self.p..self.p + n).context("truncated")?;
        self.p += n;
        Ok(s)
    }

    fn int(&mut self) -> Result<usize> {
        self.skip_space();
        ensure!(self.bytes(1)? == [4], "no int32 at {}", self.p);
        let v = i32::from_le_bytes(self.bytes(4)?.try_into()?);
        usize::try_from(v).context("negative size")
    }

    fn floats(&mut self, n: usize) -> Result<Vec<f32>> {
        let raw = self.bytes(n.checked_mul(4).context("too big")?)?;
        Ok(raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect())
    }

    fn shorts(&mut self, n: usize) -> Result<Vec<i16>> {
        let raw = self.bytes(n.checked_mul(2).context("too big")?)?;
        Ok(raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect())
    }

    fn fields(&mut self, kind: &str) -> Result<HashMap<String, Value>> {
        let end = format!("</{kind}>");
        let mut fields = HashMap::new();
        loop {
            let tag = self.token()?;
            if tag == end {
                return Ok(fields);
            }
            ensure!(tag.starts_with('<'), "bad tag {tag:?} at {}", self.p);
            let tag = tag.trim_matches(['<', '>']).to_owned();
            self.skip_space();
            let value = match self.b.get(self.p) {
                Some(4 | 8) => {
                    let n = usize::from(self.b[self.p]);
                    self.p += 1;
                    Value::Raw(self.bytes(n)?.to_vec())
                }
                Some(b'<') => Value::Other,
                None => bail!("truncated"),
                Some(_) => match self.token()? {
                    "FM" => {
                        let (r, c) = (self.int()?, self.int()?);
                        Value::Matrix(r, c, self.floats(r * c)?)
                    }
                    "SIM" => {
                        let (r, c) = (self.int()?, self.int()?);
                        Value::Q16Matrix(r, c, self.shorts(r * c)?)
                    }
                    "FV" => {
                        let n = self.int()?;
                        Value::Vector(self.floats(n)?)
                    }
                    "DM" | "DV" | "SIV" => bail!("unsupported matrix in <{tag}>"),
                    _ => Value::Other,
                },
            };
            fields.insert(tag, value);
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A random net in the stock layout, with the outputs of the PyTorch
    /// reference the stock models were checked with.
    #[test]
    fn runs_like_the_reference() {
        let mut net = Nnet::parse(include_bytes!("fixtures/tiny.nnet")).unwrap();
        let (input, want): (&[[f32; 4]], &[[f32; 2]]) = include!("fixtures/tiny.in");
        let frames = |r: std::ops::Range<usize>| input[r].iter().map(|x| x.to_vec()).collect();
        let mut got = net.run(frames(0..3));
        got.extend(net.run(frames(3..input.len())));
        assert_eq!(got.len(), want.len());
        for (t, (got, want)) in got.iter().zip(want).enumerate() {
            for (g, w) in got.iter().zip(want) {
                assert!((g - w).abs() < 1e-4, "frame {t}: {got:?} vs {want:?}");
            }
        }
        net.reset();
        let again = net.run(frames(0..1));
        assert!((again[0][0] - want[0][0]).abs() < 1e-4);
    }

    /// The reference net with a second head on the trunk's ReLU, as the
    /// command model appends its two softmax heads.
    #[test]
    fn appends_the_heads() {
        let bytes = include_bytes!("fixtures/tiny.nnet");
        let at = find(bytes, b"input=softmax objective").unwrap() + 6;
        let mut patched = bytes[..at].to_vec();
        patched.extend_from_slice(b"Append(softmax, relu)");
        patched.extend_from_slice(&bytes[at + 7..]);
        let mut net = Nnet::parse(&patched).unwrap();
        assert_eq!(net.heads.len(), 2);
        let (input, want): (&[[f32; 4]], &[[f32; 2]]) = include!("fixtures/tiny.in");
        let got = net.run(input.iter().map(|x| x.to_vec()).collect());
        for (got, want) in got.iter().zip(want) {
            assert!(got.len() > 2);
            for (g, w) in got.iter().zip(want) {
                assert!((g - w).abs() < 1e-4, "{got:?} vs {want:?}");
            }
            assert!(got[2..].iter().all(|v| *v >= 0.0));
        }
    }

    #[test]
    fn hard_swish() {
        let got = run(
            &mut [Layer::HardSwish],
            vec![vec![-4.0, -1.5, 0.0, 1.5, 4.0]],
        );
        assert_eq!(got, [[0.0, -0.375, 0.0, 1.125, 4.0]]);
    }

    #[test]
    fn rejects_what_it_cannot_run() {
        assert!(Nnet::parse(b"\0B<Nnet3> ").is_err());
        let mut bytes = include_bytes!("fixtures/tiny.nnet").to_vec();
        bytes.truncate(bytes.len() / 2);
        assert!(Nnet::parse(&bytes).is_err());
    }
}
