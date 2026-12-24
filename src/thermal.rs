#[derive(Clone, Copy)]
pub struct RcFit {
    start_s: f64,
    pub steady_c: f64,
    amplitude_c: f64,
    pub tau_s: f64,
    error: f64,
}

impl RcFit {
    pub fn temperature_at(&self, time_s: f64) -> f64 {
        self.steady_c + self.amplitude_c * (-(time_s - self.start_s) / self.tau_s).exp()
    }

    pub fn from_samples(samples: &[[f64; 2]]) -> Option<Self> {
        let [first, .., last] = samples else {
            return None;
        };
        let span = last[0] - first[0];
        if samples.len() < 12 || span < 30.0 || (last[1] - first[1]).abs() < 1.0 {
            return None;
        }
        Self::fit(samples, span, None)
    }

    pub fn from_quantized_samples(samples: &[[f64; 2]]) -> Option<Self> {
        let [first, .., last] = samples else {
            return None;
        };
        let span = last[0] - first[0];
        if samples.len() < 12 || span < 30.0 {
            return None;
        }

        // Use equal time windows of at most five seconds. Their mean timestamp
        // keeps the fit aligned with the data, including at the edges.
        let count = ((span / 5.0).ceil() as usize).min(samples.len());
        let mut bins = vec![(0.0, 0.0, 0u32); count];
        for &[time, temperature] in samples {
            let index = (((time - first[0]) * count as f64 / span) as usize).min(count - 1);
            let bin = &mut bins[index];
            bin.0 += time;
            bin.1 += temperature;
            bin.2 += 1;
        }
        let averaged: Vec<_> = bins
            .into_iter()
            .filter(|bin| bin.2 >= 2)
            .map(|(time, temp, n)| [time / f64::from(n), temp / f64::from(n)])
            .collect();
        let [start, .., end] = averaged.as_slice() else {
            return None;
        };
        let change = (end[1] - start[1]).abs();
        if averaged.len() < 6 || change < 4.0 {
            return None;
        }
        Self::fit(&averaged, span, Some(change))
    }

    fn fit(samples: &[[f64; 2]], span: f64, quantized_change: Option<f64>) -> Option<Self> {
        let first = samples[0];
        let count = samples.len() as f64;
        let mean = samples.iter().map(|point| point[1]).sum::<f64>() / count;
        let variation = samples
            .iter()
            .map(|point| (point[1] - mean).powi(2))
            .sum::<f64>();
        if variation <= f64::EPSILON {
            return None;
        }

        // For each candidate time constant, solve a linear regression for the
        // asymptote and amplitude. Search time constants on a logarithmic scale.
        let mut low = (span / 30.0).ln();
        let mut high = (span * 5.0).ln();
        let mut best: Option<Self> = None;
        let mut candidates = Vec::new();
        for _ in 0..3 {
            let step = (high - low) / 40.0;
            for index in 0..=40 {
                let tau = (low + step * f64::from(index)).exp();
                let regressor = |time_s: f64| (-(time_s - first[0]) / tau).exp();
                let mean_x = samples.iter().map(|point| regressor(point[0])).sum::<f64>() / count;
                let (covariance, variance) =
                    samples.iter().fold((0.0, 0.0), |(cov, var), point| {
                        let delta = regressor(point[0]) - mean_x;
                        (cov + delta * (point[1] - mean), var + delta * delta)
                    });
                let amplitude = covariance / variance;
                let mut fit = Self {
                    start_s: first[0],
                    steady_c: mean - amplitude * mean_x,
                    amplitude_c: amplitude,
                    tau_s: tau,
                    error: 0.0,
                };
                fit.error = samples
                    .iter()
                    .map(|point| (fit.temperature_at(point[0]) - point[1]).powi(2))
                    .sum();
                if fit.error.is_finite() {
                    if best
                        .as_ref()
                        .is_none_or(|previous| fit.error < previous.error)
                    {
                        best = Some(fit);
                    }
                    if quantized_change.is_some() {
                        candidates.push(fit);
                    }
                }
            }
            let center = best.as_ref()?.tau_s.ln();
            low = center - step;
            high = center + step;
        }

        let best = best.filter(|fit| span >= 0.5 * fit.tau_s && fit.error / variation <= 0.05)?;
        if let Some(change) = quantized_change {
            // Small differences in fit error can be caused by quantization.
            // Withhold the estimate if such a fit gives a quite different
            // steady temperature, even if its own time constant is too long.
            let error_limit = best.error + count * 0.18_f64.powi(2);
            let steady_tolerance = (0.20 * change).max(3.0);
            if candidates.iter().any(|fit| {
                fit.error <= error_limit && (fit.steady_c - best.steady_c).abs() > steady_tolerance
            }) {
                return None;
            }
        }
        Some(best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_the_asymptote_and_rejects_a_linear_trend() {
        for amplitude in [-50.0, 50.0] {
            let heating: Vec<_> = (0..=65)
                .map(|time| {
                    let t = f64::from(time);
                    [t, 75.0 + amplitude * (-t / 48.0).exp() + 0.04 * t.sin()]
                })
                .collect();
            let fit = RcFit::from_samples(&heating).unwrap();
            assert!((fit.steady_c - 75.0).abs() < 0.25);
            assert!((fit.tau_s - 48.0).abs() < 0.5);
            assert!(RcFit::from_samples(&heating[..30]).is_none());
        }
        let ramp: Vec<_> = (0..=65)
            .map(|time| [f64::from(time), 30.0 + f64::from(time) * 0.1])
            .collect();
        assert!(RcFit::from_samples(&ramp).is_none());
        let slow: Vec<_> = (0..=45)
            .map(|time| {
                let t = f64::from(time);
                [t, 75.0 - 50.0 * (-t / 140.0).exp()]
            })
            .collect();
        assert!(RcFit::from_samples(&slow).is_none());
    }

    #[test]
    fn fits_a_quantized_response_with_jitter_and_rejects_small_or_ambiguous_changes() {
        let trace = |duration: i32, tau: f64, amplitude: f64| {
            (0..=duration * 4)
                .map(|index| {
                    let t = f64::from(index) / 4.0;
                    let temperature = 65.0 + amplitude * (-t / tau).exp();
                    let jitter = 0.23 * (3.17 * t).sin() + 0.09 * (1.51 * t).sin();
                    [t, (temperature + jitter).floor()]
                })
                .collect::<Vec<_>>()
        };
        for amplitude in [-40.0, 35.0] {
            let fit = RcFit::from_quantized_samples(&trace(95, 55.0, amplitude)).unwrap();
            assert!((fit.steady_c - 65.0).abs() < 2.0);
            assert!((fit.tau_s - 55.0).abs() < 8.0);
        }
        assert!(RcFit::from_quantized_samples(&trace(29, 55.0, -40.0)).is_none());
        assert!(RcFit::from_quantized_samples(&trace(90, 45.0, -3.0)).is_none());
        assert!(RcFit::from_quantized_samples(&trace(45, 80.0, -10.0)).is_none());
    }
}
