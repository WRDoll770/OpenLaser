use std::sync::Arc;

use half::f16;
use half::slice::HalfFloatSliceExt;
use rten::{Model, NodeId, RunOptions, ThreadPool, Value};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;

use crate::StemError;

/// Frames that go through the network at once, 7.8 s.
pub const SEGMENT: usize = 343_980;
/// Frequencies and moments of the spectrum of one segment.
pub const BINS: usize = 2048;
pub const STEPS: usize = 336;
/// Real and imaginary part for the left and the right side.
pub const PLANES: usize = 4;
/// Drums, bass, everything else, vocals.
pub const SOURCES: usize = 4;

/// The network as an ONNX file with gaps where the weights belong. It repeats
/// until the end: length of a stretch (u32), the stretch itself, and unless it was
/// the last one a gap: place in the weights file, rows, columns (u32 each). In the
/// weights file the numbers have 16 bits and the columns come first.
///
/// Made from the Python original by `docs/stem-model.md`.
const RECIPE: &[u8] = include_bytes!("htdemucs.recipe");

/// Fills the gaps. `None` if the weights do not belong to the recipe.
fn assemble(mut recipe: &[u8], weights: &[u8]) -> Option<Vec<u8>> {
    fn number(from: &mut &[u8]) -> Option<usize> {
        let (number, rest) = from.split_first_chunk()?;
        *from = rest;
        Some(u32::from_le_bytes(*number) as usize)
    }

    let mut onnx = Vec::with_capacity(weights.len() * 2 + recipe.len());
    loop {
        let length = number(&mut recipe)?;
        let (stretch, rest) = recipe.split_at_checked(length)?;
        onnx.extend_from_slice(stretch);
        recipe = rest;
        if recipe.is_empty() {
            return Some(onnx);
        }
        let at = number(&mut recipe)?;
        let (rows, columns) = (number(&mut recipe)?, number(&mut recipe)?);
        let gap = weights.get(at..)?.get(..rows * columns * 2)?;
        let halves: Vec<f16> = gap
            .as_chunks()
            .0
            .iter()
            .map(|b| f16::from_le_bytes(*b))
            .collect();
        let mut values = vec![0.0; halves.len()];
        halves.convert_to_f32_slice(&mut values);
        for row in 0..rows {
            let row = values.iter().skip(row).step_by(rows);
            onnx.extend(row.flat_map(|v| v.to_le_bytes()));
        }
    }
}

/// What the network makes of one segment, one part after the other for every
/// source. The spectrum still has to be turned into sound and added.
pub struct Output {
    pub spectrum: Vec<f32>,
    pub wave: Vec<f32>,
}

pub struct Network {
    model: Model,
    inputs: [NodeId; 2],
    outputs: [NodeId; 2],
    options: RunOptions,
}

impl Network {
    /// `threads`: how many processor cores may be used at once.
    pub fn new(weights: &[u8], threads: usize) -> Result<Self, StemError> {
        let onnx = assemble(RECIPE, weights).ok_or(StemError::Damaged)?;
        let model = Model::load(onnx).map_err(|e| StemError::Model(e.to_string()))?;
        let node = |name| {
            model
                .node_id(name)
                .map_err(|e| StemError::Model(e.to_string()))
        };
        let mut options = RunOptions::default();
        options.thread_pool = Some(Arc::new(ThreadPool::with_num_threads(threads.max(1))));
        Ok(Self {
            inputs: [node("mix")?, node("spec")?],
            outputs: [node("spec_out")?, node("wave_out")?],
            options,
            model,
        })
    }

    /// `wave`: left, then right. `spectrum`: plane by plane, bin by bin.
    pub fn run(&self, wave: Vec<f32>, spectrum: Vec<f32>) -> Result<Output, StemError> {
        let wave = NdTensor::from_data([1, 2, SEGMENT], wave);
        let spectrum = NdTensor::from_data([1, PLANES, BINS, STEPS], spectrum);
        let inputs = vec![
            (self.inputs[0], wave.into()),
            (self.inputs[1], spectrum.into()),
        ];
        let [spectrum, wave] = self
            .model
            .run_n(inputs, self.outputs, Some(self.options.clone()))
            .map_err(|e| StemError::Model(e.to_string()))?;
        Ok(Output {
            spectrum: floats(spectrum, SOURCES * PLANES * BINS * STEPS)?,
            wave: floats(wave, SOURCES * 2 * SEGMENT)?,
        })
    }
}

fn floats(value: Value, length: usize) -> Result<Vec<f32>, StemError> {
    match value {
        Value::FloatTensor(tensor) if tensor.len() == length => Ok(tensor.into_data()),
        _ => Err(StemError::Model("unerwartetes Ergebnis".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_are_filled_row_by_row() {
        let halves: Vec<u8> = [9.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
            .iter()
            .flat_map(|v| f16::from_f32(*v).to_le_bytes())
            .collect();
        let mut recipe = Vec::new();
        recipe.extend(2u32.to_le_bytes());
        recipe.extend(b"ab");
        // Two rows, three columns, behind the first number.
        for number in [2u32, 2, 3, 1] {
            recipe.extend(number.to_le_bytes());
        }
        recipe.extend(b"c");
        let mut expected = b"ab".to_vec();
        expected.extend(
            [1.0f32, 3.0, 5.0, 2.0, 4.0, 6.0]
                .map(f32::to_le_bytes)
                .concat(),
        );
        expected.extend(b"c");
        assert_eq!(assemble(&recipe, &halves), Some(expected));
        assert_eq!(assemble(&recipe, &halves[..10]), None);
        assert_eq!(assemble(&recipe[..20], &halves), None);
    }

    #[test]
    fn recipe_gives_a_network_that_loads() {
        let blank = vec![0; crate::Weights::LENGTH];
        assert!(Network::new(&blank, 1).is_ok());
    }
}
