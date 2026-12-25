//! Quantas threads usar.
//!
//! Sobe o número de threads enquanto a velocidade cresce, volta atrás quando não ajuda e recua
//! na hora se a CPU ou a memória da máquina apertarem.

use crate::platform::{self, CpuTimes, DiskInfo, Memory};
use crate::{Disk, Profile};

pub(crate) const MAX_THREADS: usize = 128;

fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}
/// Valor do perfil, na ordem Leve, Automático, Máximo.
fn pick<T: Copy>(p: Profile, values: [T; 3]) -> T {
    values[p as usize]
}

/// Tamanhos que dependem do disco. Em HD, blocos grandes e poucos arquivos ao mesmo tempo, porque
/// a agulha é o gargalo. Em SSD, muitos blocos médios.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape {
    pub chunk: usize,
    /// Maior arquivo feito inteiro por uma thread.
    pub small_max: u64,
    /// Blocos em andamento por arquivo grande.
    pub depth: usize,
    /// Arquivos grandes ao mesmo tempo.
    pub big_max: usize,
}
fn worst(a: &DiskInfo, b: &DiskInfo) -> Disk {
    [Disk::Hdd, Disk::Usb, Disk::Net]
        .into_iter()
        .find(|k| a.behavior() == *k || b.behavior() == *k)
        .unwrap_or(Disk::Ssd)
}
fn same_device(a: &DiskInfo, b: &DiskInfo) -> bool {
    a.device.is_some() && a.device == b.device
}
impl Shape {
    pub fn new(src: &DiskInfo, dst: &DiskInfo) -> Shape {
        const MB: usize = 1 << 20;
        let same = same_device(src, dst);
        let hdd = worst(src, dst) == Disk::Hdd;
        let mut chunk = match (hdd, same) {
            (true, true) => 32 * MB,
            (true, false) => 16 * MB,
            _ => 4 * MB,
        };
        if platform::memory().is_some_and(|m| m.available < 2 << 30) {
            chunk = MB;
        }
        Shape {
            chunk,
            small_max: if hdd { MB } else { chunk } as u64,
            depth: if !hdd { 8 } else { 2 - usize::from(same) },
            big_max: if hdd { 1 } else { 2 + 6 * usize::from(dst.behavior() != Disk::Usb) },
        }
    }
}

/// Limite de threads para o perfil, o tipo de disco e a memória livre. `buffers` é a memória que
/// a própria operação já ocupa.
pub(crate) fn limit(p: Profile, src: &DiskInfo, dst: &DiskInfo, chunk: usize, buffers: u64) -> usize {
    let c = cores();
    let threads = match worst(src, dst) {
        Disk::Hdd if same_device(src, dst) => pick(p, [1, 2, 3]),
        Disk::Hdd => pick(p, [1, 4, 6]),
        // SSD externo já testado conta como SSD (ver `behavior`). Sem teste, não dá para saber se é
        // um pendrive: o teto é alto, a cópia começa com poucas e o ajuste só sobe se render.
        Disk::Usb => pick(p, [2, 16, 32]),
        Disk::Net => pick(p, [2, (c * 2).clamp(8, 32), 64]),
        Disk::Ssd => pick(p, [(c / 4).max(2), (c * 4).clamp(8, 64), (c * 8).clamp(16, 128)]),
    };
    let ceiling = pick(p, [128u64, 1024, 2048]) << 20;
    // Sem informação do sistema, fica na metade do teto do perfil.
    let budget = platform::memory()
        .map_or(ceiling / 2, |m| ((m.available + buffers) / 100 * pick(p, [3, 12, 25])).min(ceiling));
    ((budget / chunk as u64) as usize).clamp(1, threads.min(MAX_THREADS))
}
pub(crate) fn initial(limit: usize, src: &DiskInfo, dst: &DiskInfo) -> usize {
    let guess = if worst(src, dst) == Disk::Usb { 4 } else { cores().clamp(2, 8) };
    // Com medida, começa onde o disco mais limitado rende. O teste é só de leitura e a gravação
    // pode render menos, então não passa de 16: daí em diante, o ajuste decide.
    let measured = [src, dst].into_iter().filter_map(|d| d.speed).map(|s| s.threads.clamp(2, 16)).min();
    measured.unwrap_or(guess).min(limit)
}

/// O que o ajuste está testando.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Trial {
    /// Subiu threads. Vale se ganhou mais de 5%.
    Up,
    /// Desceu. Vale se perdeu menos de 3%: menos threads com a mesma velocidade deixam o PC livre.
    Down,
    None,
}
pub(crate) struct Tuner {
    trial: Trial,
    /// Número de threads antes do teste, para voltar atrás.
    before: usize,
    base: f64,
    sum: f64,
    count: u32,
    /// Medições a esperar antes do próximo teste.
    hold: u32,
    up_next: bool,
    cpu: Option<CpuTimes>,
    cpu_usage: f64,
    /// Medições seguidas com a CPU acima do limite.
    hot: u32,
}
impl Tuner {
    pub fn new() -> Tuner {
        Tuner {
            trial: Trial::None,
            before: 1,
            base: 0.0,
            sum: 0.0,
            count: 0,
            hold: 0,
            up_next: true,
            cpu: platform::cpu_times(),
            cpu_usage: 0.0,
            hot: 0,
        }
    }

    /// Chamada a cada quarto de segundo com a velocidade medida. Devolve o novo número de threads.
    pub fn tick(&mut self, now: usize, cap: usize, p: Profile, bytes: f64, files: f64) -> usize {
        self.step(now, cap, p, bytes, files, platform::memory())
    }
    /// Uso de CPU da máquina, em porcentagem. Chamada a cada medição, antes de `tick`.
    pub fn cpu(&mut self) -> u8 {
        self.read_cpu(platform::cpu_times());
        self.cpu_usage.round() as u8
    }
    fn read_cpu(&mut self, new: Option<CpuTimes>) {
        if let (Some(a), Some(b)) = (self.cpu, new) {
            let total = b.total.saturating_sub(a.total) as f64;
            if total > 0.0 {
                let busy = 100.0 * (1.0 - b.idle.saturating_sub(a.idle) as f64 / total);
                self.cpu_usage = (0.6 * self.cpu_usage + 0.4 * busy).clamp(0.0, 100.0);
            }
        }
        self.cpu = new;
    }
    fn step(
        &mut self,
        now: usize,
        cap: usize,
        p: Profile,
        bytes: f64,
        files: f64,
        m: Option<Memory>,
    ) -> usize {
        let tight = m.is_some_and(|m| m.available < (m.total / 20).max(300 << 20));
        self.hot = if self.cpu_usage > pick(p, [60.0, 88.0, 97.0]) { self.hot + 1 } else { 0 };
        if tight || self.hot >= 3 {
            *self = Tuner { cpu: self.cpu, cpu_usage: self.cpu_usage, hold: 8, ..Tuner::new() };
            return (now * 3 / 4).max(1);
        }
        // Arquivo pequeno custa mais em metadados do que em bytes, por isso o peso extra.
        self.sum += bytes + files * 256.0 * 1024.0;
        self.count += 1;
        if self.count < 4 {
            return now.min(cap);
        }
        // A nota de cada configuração é a média de quatro medições, cerca de 1 segundo.
        let score = self.sum / f64::from(self.count);
        self.sum = 0.0;
        self.count = 0;
        let up = (now + (now / 3).max(1)).min(cap);
        let next = match self.trial {
            Trial::Up if score > self.base * 1.05 => {
                self.base = score;
                self.before = now;
                if up == now {
                    self.trial = Trial::None;
                }
                up
            }
            Trial::Up => {
                self.trial = Trial::None;
                self.hold = 4;
                self.up_next = false;
                self.before
            }
            Trial::Down => {
                self.trial = Trial::None;
                self.up_next = true;
                if score > self.base * 0.97 {
                    self.base = score;
                    self.hold = 3;
                    now
                } else {
                    self.hold = 4;
                    self.before
                }
            }
            Trial::None if self.hold > 0 => {
                self.hold -= 1;
                now
            }
            Trial::None => {
                self.base = score;
                self.before = now;
                if up > now && (self.up_next || now <= 2) {
                    self.trial = Trial::Up;
                    up
                } else if now > 1 {
                    self.trial = Trial::Down;
                    now - (now / 5).max(1)
                } else {
                    now
                }
            }
        };
        next.clamp(1, cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Speed;

    /// Simula um disco cuja velocidade para de crescer em `knee` threads.
    fn settle(knee: usize, cap: usize) -> usize {
        let mut t = Tuner::new();
        let mut n = 4;
        let mut seen = Vec::new();
        for i in 0..400 {
            n = t.step(n, cap, Profile::Auto, n.min(knee) as f64 * 1e8, 0.0, None);
            if i >= 200 {
                seen.push(n);
            }
        }
        seen.sort();
        seen[seen.len() / 2]
    }

    #[test]
    fn finds_where_more_threads_stop_helping() {
        assert!((14..=22).contains(&settle(16, 64)), "{}", settle(16, 64));
        assert!(settle(1, 64) <= 3, "{}", settle(1, 64));
        assert!(settle(1000, 32) >= 28, "{}", settle(1000, 32));
    }

    #[test]
    fn backs_off_when_memory_is_low() {
        let low = Some(Memory { available: 100 << 20, total: 8 << 30 });
        assert_eq!(Tuner::new().step(16, 64, Profile::Auto, 1e9, 0.0, low), 12);
    }

    fn disk(kind: Disk, device: &str, threads: Option<usize>) -> DiskInfo {
        let speed =
            threads.map(|threads| Speed { sequential: 1 << 28, reads: 50_000, latency: 100, threads });
        DiskInfo { kind, device: Some(device.into()), identity: None, speed }
    }

    #[test]
    fn known_disks_start_where_they_perform() {
        let ssd = disk(Disk::Ssd, "a", Some(32));
        assert_eq!(initial(64, &ssd, &disk(Disk::Usb, "b", Some(16))), 16);
        assert_eq!(initial(64, &ssd, &disk(Disk::Usb, "b", Some(1))), 2);
        assert_eq!(initial(64, &disk(Disk::Ssd, "a", None), &disk(Disk::Usb, "b", None)), 4);
        assert_eq!(initial(3, &ssd, &ssd), 3);
        // O SSD externo já testado ganha o teto de SSD, não o de USB.
        let max = |usb: &DiskInfo| limit(Profile::Max, &ssd, usb, 4096, 0);
        assert!(max(&disk(Disk::Usb, "b", None)) <= 32);
        assert_eq!(max(&disk(Disk::Usb, "b", Some(16))), max(&disk(Disk::Ssd, "b", Some(16))));
    }

    #[test]
    fn limit_per_disk() {
        let d = |kind, n: &str| disk(kind, n, None);
        let hdd = limit(Profile::Auto, &d(Disk::Hdd, "a"), &d(Disk::Hdd, "a"), 1 << 20, 0);
        assert!(hdd <= 2);
        assert!(limit(Profile::Light, &d(Disk::Net, "a"), &d(Disk::Ssd, "b"), 1 << 20, 0) <= 2);
    }
}
