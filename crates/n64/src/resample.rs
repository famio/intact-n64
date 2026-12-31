//! The console's samples to the host's rate, by cubic (Catmull-Rom) interpolation.

/// Samples kept for a host that does not take them, two for each moment.
const KEPT: usize = 0x2_0000;

pub struct Resampler {
    /// What comes in and what goes out, a second.
    source: f64,
    rate: f64,
    ratio: f64,
    step: f64,
    /// Where the next output sample falls, in input samples past `history[1]`.
    pos: f64,
    history: [[f32; 2]; 4],
    out: Vec<f32>,
}

impl Resampler {
    pub fn new(rate: u32) -> Self {
        Self {
            source: rate as f64,
            rate: rate as f64,
            ratio: 1.0,
            step: 1.0,
            pos: 0.0,
            history: [[0.0; 2]; 4],
            out: Vec::new(),
        }
    }

    /// Scales the output rate; values outside 0.5..=2 are clamped.
    pub fn set_ratio(&mut self, ratio: f64) {
        self.ratio = if ratio.is_finite() { ratio.clamp(0.5, 2.0) } else { 1.0 };
        self.step = self.source / (self.rate * self.ratio);
    }

    /// The rate of the samples to come.
    pub fn set_source(&mut self, source: f64) {
        self.source = source;
        self.step = self.source / (self.rate * self.ratio);
    }

    pub fn push(&mut self, [left, right]: [i16; 2]) {
        let sample = [left, right].map(|side| side as f32 / 32768.0);
        self.history = [self.history[1], self.history[2], self.history[3], sample];
        // Output samples between history[1] and history[2].
        while self.pos < 1.0 {
            let t = self.pos as f32;
            for side in 0..2 {
                let [p0, p1, p2, p3] = self.history.map(|h| h[side]);
                let cubic = 3.0 * (p1 - p2) + p3 - p0;
                let square = 2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3;
                let value = p1 + 0.5 * t * (p2 - p0 + t * (square + t * cubic));
                // The curve can go past its points.
                self.out.push(value.clamp(-1.0, 1.0));
            }
            self.pos += self.step;
        }
        self.pos -= 1.0;
        if self.out.len() > KEPT {
            self.out.drain(..KEPT / 2);
        }
    }

    pub fn drain(&mut self, out: &mut Vec<f32>) {
        out.append(&mut self.out);
    }
}
