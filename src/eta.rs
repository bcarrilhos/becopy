//! Quanto falta.
//!
//! Dividir os bytes que restam pela velocidade do momento dá um número que pula: mil arquivos
//! pequenos demoram muito mais do que um grande do mesmo tamanho. Aqui o tempo tem duas partes,
//! uma por byte e outra por arquivo, e as duas são aprendidas durante a cópia.

/// Peso inicial de um arquivo, em bytes, até haver medições que separem as duas partes.
const FILE_WEIGHT: f64 = 256.0 * 1024.0;
/// As medições perdem metade do peso a cada tantos segundos.
const HALF_LIFE: f64 = 60.0;
/// Uma medição curta demais é quase só ruído: junta pelo menos este tempo.
const WINDOW: f64 = 1.0;
/// Tempo de cópia antes de arriscar uma previsão.
const WARM_UP: f64 = 3.0;
/// Segundos em que o número mostrado alcança uma previsão nova.
const CATCH_UP: f64 = 15.0;

#[derive(Default)]
pub(crate) struct Eta {
    // Medição sendo juntada.
    time: f64,
    bytes: f64,
    files: f64,
    // Somas do ajuste por mínimos quadrados: tempo = a * bytes + b * arquivos.
    bb: f64,
    bf: f64,
    ff: f64,
    bt: f64,
    ft: f64,
    // Totais com o mesmo desconto, para a velocidade média.
    total_time: f64,
    total_effort: f64,
    elapsed: f64,
    shown: Option<f64>,
}

impl Eta {
    /// Registra o que foi feito em `dt` segundos.
    pub fn record(&mut self, dt: f64, bytes: f64, files: f64) {
        self.elapsed += dt;
        self.time += dt;
        self.bytes += bytes;
        self.files += files * FILE_WEIGHT;
        if self.time < WINDOW {
            return;
        }
        let (t, b, f) = (self.time, self.bytes, self.files);
        (self.time, self.bytes, self.files) = (0.0, 0.0, 0.0);
        let keep = 0.5f64.powf(t / HALF_LIFE);
        let add = |sum: &mut f64, x: f64| *sum = *sum * keep + x;
        add(&mut self.bb, b * b);
        add(&mut self.bf, b * f);
        add(&mut self.ff, f * f);
        add(&mut self.bt, b * t);
        add(&mut self.ft, f * t);
        add(&mut self.total_time, t);
        add(&mut self.total_effort, b + f);
    }

    /// Segundos por byte e por unidade de peso de arquivo.
    fn costs(&self) -> Option<(f64, f64)> {
        if self.total_effort <= 0.0 {
            return None;
        }
        let mean = self.total_time / self.total_effort;
        // Se todas as medições têm a mesma mistura de tamanhos, não dá para separar as partes. O
        // termo `pull` puxa as duas para a média, com pouca força quando há informação de verdade.
        let pull = 0.02 * (self.bb + self.ff);
        let (bb, ff) = (self.bb + pull, self.ff + pull);
        let (bt, ft) = (self.bt + pull * mean, self.ft + pull * mean);
        let det = bb * ff - self.bf * self.bf;
        let a = (bt * ff - ft * self.bf) / det;
        let b = (ft * bb - bt * self.bf) / det;
        // Custo negativo não existe: a parte que sobra explica tudo sozinha.
        Some(match (a > 0.0, b > 0.0) {
            (true, true) => (a, b),
            (false, _) => (0.0, ft / ff),
            (_, false) => (bt / bb, 0.0),
        })
    }

    /// Segundos que faltam, para mostrar. Chamar uma vez a cada `dt` segundos.
    pub fn update(&mut self, dt: f64, bytes: f64, files: f64) -> Option<f64> {
        if self.elapsed < WARM_UP {
            return None;
        }
        let (a, b) = self.costs()?;
        let guess = a * bytes + b * files * FILE_WEIGHT;
        // O número anda para trás com o relógio e só se corrige aos poucos.
        let shown = self.shown.map_or(guess, |s| {
            let s = (s - dt).max(0.0);
            // Perto do fim, corrigir devagar deixaria o número atrás da realidade.
            s + (guess - s) * (dt / CATCH_UP.min(guess / 4.0).max(dt))
        });
        self.shown = Some(shown);
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: f64 = 1048576.0;

    /// Simula uma cópia em um disco com custo fixo por arquivo e velocidade que oscila. Cada fase é
    /// (arquivos, tamanho médio). Devolve, por instante, (faltava de verdade, previsto, ingênuo).
    fn simulate(phases: &[(f64, f64)]) -> Vec<(f64, f64, f64)> {
        let (per_byte, per_file, dt) = (1.0 / (60.0 * MB), 0.010, 0.25);
        let mut left: Vec<(f64, f64)> = phases.to_vec();
        let (mut eta, mut out, mut speed) = (Eta::default(), Vec::new(), 0.0);
        let mut seed = 1u32;
        while let Some(phase) = left.iter_mut().find(|p| p.0 > 0.0) {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let jitter = 0.4 + 1.2 * f64::from(seed >> 16) / 65536.0;
            let n = (dt * jitter / (per_file + phase.1 * per_byte)).min(phase.0);
            phase.0 -= n;
            let bps = n * phase.1 / dt;
            speed = if speed == 0.0 { bps } else { speed * 0.75 + bps * 0.25 };
            eta.record(dt, n * phase.1, n);
            let (files, bytes) = left.iter().fold((0.0, 0.0), |s, p| (s.0 + p.0, s.1 + p.0 * p.1));
            let truth = files * per_file + bytes * per_byte;
            if let Some(e) = eta.update(dt, bytes, files) {
                out.push((truth, e, bytes / speed));
            }
        }
        out
    }
    /// Quanto o número muda, em média, de um instante para o outro, além do relógio andar.
    fn jumpiness(v: impl Iterator<Item = f64>) -> f64 {
        let v: Vec<f64> = v.collect();
        v.windows(2).map(|w| (w[1] - w[0] + 0.25).abs()).sum::<f64>() / v.len() as f64
    }

    #[test]
    fn stays_steady_with_small_files() {
        let r = simulate(&[(60_000.0, 60_000.0)]);
        let (new, naive) = (jumpiness(r.iter().map(|x| x.1)), jumpiness(r.iter().map(|x| x.2)));
        assert!(new * 20.0 < naive, "novo {new:.2} s, ingênuo {naive:.2} s");
        for (truth, e, _) in r.iter().filter(|x| x.0 > 30.0).skip(40) {
            assert!((e / truth - 1.0).abs() < 0.15, "faltavam {truth:.0} s, previu {e:.0} s");
        }
    }

    #[test]
    fn learns_the_cost_per_file_before_the_small_ones_come() {
        // Metade do tempo com mistura de tamanhos, depois só pequenos.
        let mixed = [(20.0, 40.0 * MB), (2_000.0, 60_000.0)].repeat(4);
        let phases: Vec<_> = mixed.into_iter().chain([(20_000.0, 60_000.0)]).collect();
        let r = simulate(&phases);
        // Aos 60 s, ainda copiando a parte mista.
        let (truth, e, naive) = r[240];
        assert!((e / truth - 1.0).abs() < 0.25, "faltavam {truth:.0} s, previu {e:.0} s, ingênuo {naive:.0}");
    }

    #[test]
    fn nothing_to_say_without_progress() {
        let mut e = Eta::default();
        for _ in 0..40 {
            e.record(0.25, 0.0, 0.0);
        }
        assert_eq!(e.update(0.25, 1e9, 10.0), None);
    }
}
