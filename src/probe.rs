//! Teste de leitura de um disco. Só lê arquivos que já existem; nada é gravado.
//!
//! Mede três coisas, sempre sem o cache do sistema: a velocidade em sequência, o tempo de uma
//! leitura pequena e com quantas threads as leituras pequenas param de render.

use crate::buffer::Buffer;
use crate::platform::{self, read_full};
use std::collections::VecDeque;
use std::fs::File;
use std::path::PathBuf;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Leitura pequena e leitura em sequência.
const SMALL: usize = 16 << 10;
const LARGE: usize = 2 << 20;
/// Arquivos menores ficam fora da amostra.
const FILE_MIN: u64 = 1 << 20;
/// A amostra precisa ser grande, ou caberia no cache interno do disco e um HD pareceria um SSD.
const SAMPLE_MIN: u64 = 256 << 20;
const SAMPLE_ENOUGH: u64 = 4 << 30;
const FILES_MAX: usize = 128;
/// Arquivos abertos por thread. Alternar entre eles espalha as leituras pelo disco.
const FILES_PER_THREAD: usize = 4;
const STEPS: [usize; 6] = [1, 2, 4, 8, 16, 32];
const SEARCH_TIME: Duration = Duration::from_secs(2);
const STEP_TIME: Duration = Duration::from_millis(200);
const SEQUENTIAL_TIME: Duration = Duration::from_millis(300);

/// Resultado do teste de um disco.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Speed {
    /// Bytes por segundo lendo em sequência.
    pub sequential: u64,
    /// Leituras de 16 KB por segundo, em posições sorteadas, com o melhor número de threads.
    pub reads: u64,
    /// Tempo de uma dessas leituras com uma só thread, em microssegundos (mediana).
    pub latency: u64,
    /// Menor número de threads que chega perto da melhor velocidade.
    pub threads: usize,
}

/// Testa o disco lendo arquivos que estão sob `roots`. Leva de 1 a 4 segundos. `None` se `stop`
/// foi ligado, se não há arquivos suficientes ou se o sistema não permite ler sem cache.
pub fn measure(roots: &[PathBuf], stop: &AtomicBool) -> Option<Speed> {
    let files = sample(roots, stop);
    if files.iter().map(|f| f.1).sum::<u64>() < SAMPLE_MIN {
        return None;
    }
    let sequential = read_sequential(&files, stop)?;
    let mut readers: Vec<Reader> =
        (0..STEPS[STEPS.len() - 1]).filter_map(|i| Reader::new(&files, i)).collect();
    let mut latency = 0;
    let mut results = Vec::new();
    for n in STEPS {
        if n > readers.len() {
            break;
        }
        let (rate, median) = read_scattered(&mut readers[..n], stop)?;
        results.push((n, rate));
        if n == 1 {
            latency = median.as_micros() as u64;
        }
        // Em HD, mais threads só fariam o teste demorar.
        if n == 4 && latency >= crate::disks::SEEK_LATENCY {
            break;
        }
    }
    let (threads, reads) = knee(&results)?;
    Some(Speed { sequential, reads: reads as u64, latency, threads })
}

/// Menor número de threads com pelo menos 90% da melhor velocidade, e essa melhor velocidade.
fn knee(results: &[(usize, f64)]) -> Option<(usize, f64)> {
    let best = results.iter().map(|r| r.1).fold(0.0, f64::max);
    let first = results.iter().find(|r| r.1 >= best * 0.9)?;
    (best > 0.0).then_some((first.0, best))
}

/// Procura os maiores arquivos legíveis, sem sair do volume de cada raiz nem seguir links.
fn sample(roots: &[PathBuf], stop: &AtomicBool) -> Vec<(PathBuf, u64)> {
    let start = Instant::now();
    let mut found: Vec<(PathBuf, u64)> = Vec::new();
    let mut total = 0;
    let mut queue: VecDeque<(PathBuf, u64)> = roots
        .iter()
        .filter_map(|r| r.metadata().ok().map(|m| (r.clone(), platform::volume_of(&m))))
        .collect();
    'search: while let Some((dir, volume)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            if stop.load(Relaxed) {
                return Vec::new();
            }
            if start.elapsed() > SEARCH_TIME || (total >= SAMPLE_ENOUGH && found.len() >= FILES_MAX) {
                break 'search;
            }
            // `DirEntry::metadata` não segue links.
            let Ok(m) = e.metadata() else { continue };
            if !platform::is_local(&m) || platform::volume_of(&m) != volume {
                continue;
            }
            if m.is_dir() {
                queue.push_back((e.path(), volume));
            } else if m.is_file() && m.len() >= FILE_MIN {
                total += m.len();
                found.push((e.path(), m.len()));
            }
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.1));
    found.dedup_by(|a, b| a.0 == b.0);
    found.into_iter().filter(|f| platform::open_uncached(&f.0).is_ok()).take(FILES_MAX).collect()
}

fn read_sequential(files: &[(PathBuf, u64)], stop: &AtomicBool) -> Option<u64> {
    let mut buffer = Buffer::new(LARGE)?;
    let mut bytes = 0;
    let mut start = None;
    'files: for (path, size) in files {
        let Ok(file) = platform::open_uncached(path) else { continue };
        for i in 0..size / LARGE as u64 {
            if stop.load(Relaxed) {
                return None;
            }
            if read_full(&file, &mut buffer, i * LARGE as u64).ok() != Some(LARGE) {
                break;
            }
            // A primeira leitura não conta: o disco podia estar dormindo.
            let start = *start.get_or_insert_with(Instant::now);
            if i > 0 || bytes > 0 {
                bytes += LARGE as u64;
            }
            if start.elapsed() >= SEQUENTIAL_TIME {
                break 'files;
            }
        }
    }
    let seconds = start?.elapsed().as_secs_f64();
    (bytes > 0 && seconds > 0.0).then_some((bytes as f64 / seconds) as u64)
}

/// Arquivos, buffer e sorteio de uma thread. Cada uma tem as próprias aberturas, porque o Windows
/// faz uma operação por vez em cada abertura.
struct Reader {
    files: Vec<(File, u64)>,
    buffer: Buffer,
    random: u64,
}
impl Reader {
    fn new(files: &[(PathBuf, u64)], id: usize) -> Option<Reader> {
        let stride = (files.len() / FILES_PER_THREAD).max(1);
        let files: Vec<_> = (0..FILES_PER_THREAD.min(files.len()))
            .map(|k| &files[(id + k * stride) % files.len()])
            .filter_map(|(p, size)| Some((platform::open_uncached(p).ok()?, size / SMALL as u64)))
            .collect();
        let random = (id as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (!files.is_empty()).then_some(Reader { files, buffer: Buffer::new(SMALL)?, random })
    }
    /// Uma leitura em posição sorteada. Devolve quanto demorou.
    fn read(&mut self) -> Option<Duration> {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        let n = self.files.len() as u64;
        let (file, blocks) = &self.files[(self.random % n) as usize];
        let offset = (self.random / n) % blocks * SMALL as u64;
        let start = Instant::now();
        (read_full(file, &mut self.buffer, offset).ok()? == SMALL).then(|| start.elapsed())
    }
}

/// Todas as threads de `readers` leem juntas. Devolve leituras por segundo e a mediana do tempo.
/// `None` se alguma leitura falhar: um disco com erro não dá uma medida em que se possa confiar.
fn read_scattered(readers: &mut [Reader], stop: &AtomicBool) -> Option<(f64, Duration)> {
    let barrier = Barrier::new(readers.len());
    let results: Vec<Option<(Vec<Duration>, Duration)>> = std::thread::scope(|s| {
        let threads: Vec<_> = readers
            .iter_mut()
            .map(|r| {
                let barrier = &barrier;
                s.spawn(move || {
                    barrier.wait();
                    let start = Instant::now();
                    let mut times = Vec::new();
                    while start.elapsed() < STEP_TIME {
                        if stop.load(Relaxed) {
                            return None;
                        }
                        times.push(r.read()?);
                    }
                    Some((times, start.elapsed()))
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().ok().flatten()).collect()
    });
    let mut all = Vec::new();
    let mut longest = Duration::ZERO;
    for r in results {
        let (times, elapsed) = r?;
        all.extend(times);
        longest = longest.max(elapsed);
    }
    all.sort();
    Some((all.len() as f64 / longest.as_secs_f64(), *all.get(all.len() / 2)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knee_is_the_cheapest_good_result() {
        assert_eq!(knee(&[(1, 100.0), (2, 190.0), (4, 300.0), (8, 310.0)]), Some((4, 310.0)));
        assert_eq!(knee(&[(1, 100.0), (2, 101.0), (4, 80.0)]), Some((1, 101.0)));
        assert_eq!(knee(&[(1, 0.0)]), None);
        assert_eq!(knee(&[]), None);
    }
}
