pub mod oscilloscope;
pub mod spectroscope;
pub mod vectorscope;

use crossterm::event::Event;
use ratatui::{
	style::{Color, Style},
	symbols::Marker,
	widgets::{Axis, Dataset, GraphType},
};

use crate::scope_tui::SampleTape;

pub enum Dimension {
	X,
	Y,
}

#[derive(Debug, Clone, Default)]
pub struct GraphConfig {
	pub pause: bool,
	pub samples: u32,
	pub initial_samples: u32,
	pub sampling_rate: u32,
	pub scale: f64,
	pub chunks: u32,
	pub scatter: bool,
	pub references: bool,
	pub marker_type: Marker,
	pub palette: Vec<Color>,
	pub labels_color: Color,
	pub axis_color: Color,
}

impl GraphConfig {
	pub fn palette(&self, index: usize) -> Color {
		*self
			.palette
			.get(index % self.palette.len())
			.unwrap_or(&Color::White)
	}
}

#[allow(clippy::ptr_arg)]
pub trait DisplayMode {
	fn bounds(&self, cfg: &GraphConfig, dimension: Dimension) -> [f64; 2];
	fn process(&mut self, cfg: &GraphConfig, data: &SampleTape) -> Vec<DataSet>;

	fn axis(&self, cfg: &GraphConfig, dimension: Dimension) -> Axis<'static> {
		Axis::default().style(Style::default().fg(cfg.axis_color)).bounds(self.bounds(cfg, dimension))
	}
	fn channel_name(&self, index: usize) -> String {
		format!("{index}")
	}
	fn references(&self, _cfg: &GraphConfig) -> Vec<DataSet> {
		vec![]
	}
	fn handle(&mut self, _event: Event) {}
}

pub struct DataSet {
	name: Option<String>,
	data: Vec<(f64, f64)>,
	marker_type: Marker,
	graph_type: GraphType,
	color: Color,
}

impl<'a> From<&'a DataSet> for Dataset<'a> {
	fn from(ds: &'a DataSet) -> Dataset<'a> {
		let mut out = Dataset::default();
		if let Some(name) = &ds.name {
			out = out.name(name.clone());
		}
		out.marker(ds.marker_type)
			.graph_type(ds.graph_type)
			.style(Style::default().fg(ds.color))
			.data(&ds.data)
	}
}

impl DataSet {
	pub fn new(
		name: Option<String>,
		data: Vec<(f64, f64)>,
		marker_type: Marker,
		graph_type: GraphType,
		color: Color,
	) -> Self {
		DataSet {
			name,
			data,
			marker_type,
			graph_type,
			color,
		}
	}

	pub fn thin(&mut self, [left, right]: [f64; 2], cells: u16) {
		if self.marker_type != Marker::Braille || self.graph_type != GraphType::Line {
			return;
		}
		let dots = f64::from(cells) * 2.0;
		let column = |x: f64| match x {
			x if x < left => -1.0,
			x if x > right => dots,
			x => ((x - left) * (dots - 1.0) / (right - left)).round(),
		};
		let mut kept = Vec::with_capacity(self.data.len().min(8 * usize::from(cells) + 8));
		for run in self.data.chunk_by(|a, b| a.1.is_finite() && b.1.is_finite() && column(a.0) == column(b.0)) {
			if run.len() <= 4 {
				kept.extend_from_slice(run);
				continue;
			}
			let (mut low, mut high) = (run[0], run[0]);
			for &p in run {
				if p.1 < low.1 {
					low = p;
				}
				if p.1 > high.1 {
					high = p;
				}
			}
			kept.extend([run[0], low, high, run[run.len() - 1]]);
		}
		self.data = kept;
	}
}

pub fn update_value_f(
	val: &mut f64,
	base: f64,
	magnitude: f64,
	range: std::ops::Range<f64>,
) {
	let delta = base * magnitude;
	if *val + delta > range.end {
		*val = range.end;
	} else if *val + delta < range.start {
		*val = range.start;
	} else {
		*val += delta;
	}
}

pub fn update_value_i(
	val: &mut u32,
	inc: bool,
	base: u32,
	magnitude: f64,
	range: std::ops::Range<u32>,
) {
	let delta = (base as f64 * magnitude) as u32;
	if inc {
		if range.end - delta < *val {
			*val = range.end;
		} else {
			*val += delta;
		}
	} else if range.start + delta > *val {
		*val = range.start;
	} else {
		*val -= delta;
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use ratatui::{
		buffer::Buffer,
		layout::Rect,
		widgets::{Chart, Widget},
	};

	fn picture(data: &DataSet, area: Rect, x: [f64; 2], y: [f64; 2]) -> Buffer {
		let mut buf = Buffer::empty(area);
		Chart::new(vec![Dataset::from(data)])
			.x_axis(Axis::default().bounds(x))
			.y_axis(Axis::default().bounds(y))
			.legend_position(None)
			.render(area, &mut buf);
		buf
	}

	#[test]
	fn a_thinned_line_is_the_same_picture_dot_for_dot() {
		let mut seed = 7_u32;
		let mut random = move || {
			seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
			f64::from(seed >> 8) / f64::from(1 << 24)
		};
		let mut thinner = 0;
		for round in 0..400 {
			let area = Rect::new(0, 0, 4 + (random() * 120.0) as u16, 2 + (random() * 30.0) as u16);
			let count = 1 + (random() * 6_000.0) as usize;
			let spread = random() * 12.0;
			let points: Vec<(f64, f64)> = (0..count)
				.map(|i| {
					let y = (random() - 0.3) * spread;
					match round % 3 {
						0 => ((i as f64 * 2.3).ln(), y),
						1 => (i as f64 / count as f64 * 10.0, y),
						_ => ((i as f64 / 90.0).sin() * 6.0, (i as f64 / 70.0).cos() * spread + y / 9.0),
					}
				})
				.collect();
			let (x, y) = if round % 3 == 0 { ([3.0, 9.0], [0.0, 7.5]) } else { ([0.0, 10.0], [-5.0, 5.0]) };
			let whole = DataSet::new(None, points.clone(), Marker::Braille, GraphType::Line, Color::Red);
			let mut thin = DataSet::new(None, points, Marker::Braille, GraphType::Line, Color::Red);
			thin.thin(x, area.width);
			assert!(thin.data.len() <= whole.data.len());
			thinner += usize::from(thin.data.len() * 4 < whole.data.len());
			assert_eq!(picture(&whole, area, x, y), picture(&thin, area, x, y), "round {round}, {area:?}, {count} points");
		}
		assert!(thinner > 100, "only {thinner} got much shorter");
	}
}
