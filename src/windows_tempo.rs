//! Pitch-preserving time stretching for voice-note playback speeds (WSOLA).
//! Output frame `n` plays source frame `n * speed`, give or take the search
//! radius, so callers can map output back to source position.

/// Streaming WSOLA stretcher over interleaved f32. Speed 1.0 passes samples
/// through unchanged. Otherwise each 10 ms synthesis hop overlap-adds a
/// 20 ms periodic Hann window of input taken near `hop * speed` past the
/// previous one, shifted by up to 7.5 ms to best continue the previous
/// output on a mono downmix. The output depends only on the input and speed,
/// never on how either is chunked.
pub struct Tempo {
    channels: usize,
    /// Synthesis hop in frames; the window is twice this.
    hop: usize,
    /// Search radius around the nominal analysis position, in frames.
    radius: usize,
    /// Coarse search stride, in frames and in compared samples.
    stride: usize,
    window: Vec<f32>,
    speed: f64,
    /// Interleaved input from absolute frame `start`, and its mono downmix
    /// (only kept when stretching).
    input: Vec<f32>,
    mono: Vec<f32>,
    start: usize,
    /// Input frames pushed since the last reset.
    received: usize,
    finished: bool,
    /// Output frames owed in total, once finished.
    total: Option<usize>,
    /// Segments overlap-added so far; segment `k` starts at output `k * hop`.
    segments: usize,
    /// Source frame of the previous segment.
    previous: usize,
    /// The previous segment's windowed second half.
    tail: Vec<f32>,
    /// One completed hop of output, pulled from `taken`.
    ready: Vec<f32>,
    taken: usize,
    /// Output frames completed so far.
    emitted: usize,
}

impl Tempo {
    pub fn new(channels: usize, rate: u32) -> Self {
        let channels = channels.max(1);
        let rate = rate as usize;
        let hop = (rate / 100).max(1);
        let window = (0..2 * hop)
            .map(|index| {
                let phase = std::f64::consts::PI * index as f64 / hop as f64;
                (0.5 - 0.5 * phase.cos()) as f32
            })
            .collect();
        Self {
            channels,
            hop,
            radius: rate * 3 / 400,
            stride: (rate / 12_000).max(1),
            window,
            speed: 1.,
            input: Vec::new(),
            mono: Vec::new(),
            start: 0,
            received: 0,
            finished: false,
            total: None,
            segments: 0,
            previous: 0,
            tail: vec![0.; hop * channels],
            ready: Vec::with_capacity(hop * channels),
            taken: 0,
            emitted: 0,
        }
    }

    /// Drops all input and output and starts over at `speed` (0.5 to 2.0).
    pub fn reset(&mut self, speed: f64) {
        self.speed = speed;
        self.input.clear();
        self.mono.clear();
        self.start = 0;
        self.received = 0;
        self.finished = false;
        self.total = None;
        self.segments = 0;
        self.previous = 0;
        self.tail.fill(0.);
        self.ready.clear();
        self.taken = 0;
        self.emitted = 0;
    }

    /// Adds interleaved input; a trailing partial frame is ignored, and so is
    /// input after `finish`.
    pub fn push(&mut self, input: &[f32]) {
        if self.finished {
            return;
        }
        let frames = input.len() / self.channels;
        let input = &input[..frames * self.channels];
        self.received += frames;
        self.input.extend_from_slice(input);
        if !self.passthrough() {
            let scale = 1. / self.channels as f32;
            self.mono.extend(
                input
                    .chunks_exact(self.channels)
                    .map(|frame| frame.iter().sum::<f32>() * scale),
            );
        }
    }

    /// Input frames not yet stretched.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn buffered(&self) -> usize {
        if self.passthrough() {
            self.input.len() / self.channels
        } else {
            self.received.saturating_sub(self.nominal(self.segments))
        }
    }

    /// Appends up to `max_frames` frames to `output` and returns how many.
    /// Fewer means more input is needed, or after `finish`, the end.
    pub fn pull(&mut self, output: &mut Vec<f32>, max_frames: usize) -> usize {
        let channels = self.channels;
        if self.passthrough() {
            let frames = max_frames.min(self.input.len() / channels);
            output.extend(self.input.drain(..frames * channels));
            return frames;
        }
        let mut count = 0;
        while count < max_frames {
            if self.taken == self.ready.len() && !self.segment() {
                break;
            }
            let frames = (max_frames - count).min((self.ready.len() - self.taken) / channels);
            output.extend_from_slice(&self.ready[self.taken..self.taken + frames * channels]);
            self.taken += frames * channels;
            count += frames;
        }
        self.compact();
        count
    }

    /// Marks the end of input: later pulls drain the rest, `input / speed`
    /// frames in all, then return 0.
    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.passthrough() {
            return;
        }
        self.total = Some((self.received as f64 / self.speed).round() as usize);
        // Silence past the end, enough for every remaining segment's search.
        let padding = self.radius + 2 * self.hop + 2;
        self.input
            .resize(self.input.len() + padding * self.channels, 0.);
        self.mono.resize(self.mono.len() + padding, 0.);
    }

    fn passthrough(&self) -> bool {
        self.speed == 1.
    }

    /// Nominal source frame of segment `k`; computed afresh so the ratio
    /// never drifts.
    fn nominal(&self, k: usize) -> usize {
        (k as f64 * self.hop as f64 * self.speed).round() as usize
    }

    /// Overlap-adds the next segment into `ready`, if input allows.
    fn segment(&mut self) -> bool {
        let (hop, channels) = (self.hop, self.channels);
        let k = self.segments;
        let limit = self
            .total
            .map_or(usize::MAX, |total| total - self.emitted.min(total));
        if limit == 0 {
            return false;
        }
        let nominal = self.nominal(k);
        let end = self.start + self.mono.len();
        if nominal + self.radius + 2 * hop > end {
            return false;
        }
        let position = if k == 0 { 0 } else { self.search(nominal) };
        let at = (position - self.start) * channels;
        let span = hop * channels;
        let segment = &self.input[at..at + 2 * span];
        self.ready.clear();
        self.taken = 0;
        if k == 0 {
            // Nothing precedes the first segment, so its rising half is kept whole.
            self.ready.extend_from_slice(&segment[..span]);
        } else {
            self.ready.extend(
                segment[..span]
                    .iter()
                    .zip(&self.tail)
                    .enumerate()
                    .map(|(index, (sample, tail))| tail + sample * self.window[index / channels]),
            );
        }
        for (index, (tail, sample)) in self.tail.iter_mut().zip(&segment[span..]).enumerate() {
            *tail = sample * self.window[hop + index / channels];
        }
        let frames = hop.min(limit);
        self.ready.truncate(frames * channels);
        self.emitted += frames;
        self.previous = position;
        self.segments += 1;
        true
    }

    /// The source frame within the radius of `nominal` whose mono downmix
    /// best matches the natural continuation of the previous segment, by
    /// normalised cross-correlation: a coarse pass, then a fine one around it.
    fn search(&self, nominal: usize) -> usize {
        let hop = self.hop;
        let low = nominal.saturating_sub(self.radius).max(self.start);
        let high = nominal + self.radius;
        let target = self.previous + hop - self.start;
        let target = &self.mono[target..target + hop];
        let score = |position: usize, stride: usize| {
            let candidate = &self.mono[position - self.start..position - self.start + hop];
            let (mut product, mut energy) = (0f32, 0f32);
            for (a, b) in target.iter().zip(candidate).step_by(stride) {
                product += a * b;
                energy += b * b;
            }
            product / (energy + 1e-9).sqrt()
        };
        let best_of = |range: std::iter::StepBy<std::ops::RangeInclusive<usize>>,
                       stride: usize,
                       start: usize| {
            let mut best = (start, score(start, stride));
            for position in range {
                let value = score(position, stride);
                if value > best.1 {
                    best = (position, value);
                }
            }
            best.0
        };
        let stride = self.stride;
        let coarse = best_of((low..=high).step_by(stride), stride, nominal.max(low));
        if stride == 1 {
            return coarse;
        }
        let fine_low = coarse.saturating_sub(stride - 1).max(low);
        let fine_high = (coarse + stride - 1).min(high);
        best_of((fine_low..=fine_high).step_by(1), 1, coarse)
    }

    /// Drops input no later segment can read.
    fn compact(&mut self) {
        if self.segments == 0 {
            return;
        }
        let keep = (self.previous + self.hop)
            .min(self.nominal(self.segments).saturating_sub(self.radius))
            .max(self.start);
        let drop = keep - self.start;
        if drop == 0 {
            return;
        }
        self.input.drain(..drop * self.channels);
        self.mono.drain(..drop);
        self.start = keep;
    }
}

#[cfg(test)]
#[path = "windows_tempo_tests.rs"]
mod tests;
