//! Fila de operações: uma cópia espera a outra terminar.
//!
//! Só a gravação espera. A leitura e as perguntas de cada operação acontecem logo, então dá para
//! responder tudo e sair de perto.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};

/// Fila compartilhada pelas operações de um programa.
#[derive(Default)]
pub struct Queue(Mutex<State>);
#[derive(Default)]
struct State {
    next: u64,
    running: usize,
    /// Quem está pronto e espera a vez, na ordem em que foi pedido.
    waiting: BTreeSet<u64>,
}

/// Lugar de uma operação na fila. Sair da fila é largar o lugar.
pub(crate) struct Ticket {
    queue: Arc<Queue>,
    number: u64,
    running: bool,
}
impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Reserva um lugar. A ordem é a dos pedidos, mas quem ainda não está pronto não segura os outros.
    pub(crate) fn ticket(self: &Arc<Queue>) -> Ticket {
        let mut s = self.lock();
        s.next += 1;
        Ticket { queue: self.clone(), number: s.next, running: false }
    }
}
impl Ticket {
    /// Tenta começar. Com `force`, começa mesmo que haja outra em andamento. Se não der, devolve
    /// quantas operações terminam antes desta.
    pub(crate) fn start(&mut self, force: bool) -> Result<(), usize> {
        let mut s = self.queue.lock();
        if self.running {
            return Ok(());
        }
        s.waiting.insert(self.number);
        let ahead = s.running + s.waiting.range(..self.number).count();
        if ahead > 0 && !force {
            return Err(ahead);
        }
        s.waiting.remove(&self.number);
        s.running += 1;
        self.running = true;
        Ok(())
    }
    /// Terminou ou desistiu: libera a vez.
    pub(crate) fn finish(&mut self) {
        let mut s = self.queue.lock();
        s.waiting.remove(&self.number);
        s.running -= usize::from(std::mem::take(&mut self.running));
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_at_a_time_in_order() {
        let q = Arc::new(Queue::default());
        let [mut a, mut b, mut c, mut d] = std::array::from_fn(|_| q.ticket());
        // A primeira ainda não está pronta, então não segura a segunda.
        assert_eq!(b.start(false), Ok(()));
        assert_eq!(c.start(false), Err(1));
        assert_eq!(a.start(false), Err(1));
        assert_eq!(c.start(false), Err(2));
        assert_eq!(d.start(true), Ok(()));
        b.finish();
        assert_eq!(a.start(false), Err(1));
        drop(d);
        assert_eq!(c.start(false), Err(1));
        drop(a);
        assert_eq!(c.start(false), Ok(()));
    }
}
