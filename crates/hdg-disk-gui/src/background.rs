//! Travaux exécutés hors du thread d'interface.

use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Un travail à la fois, dont le résultat est relevé à l'image suivante.
pub struct Background<T>(Option<Receiver<T>>);

impl<T> Default for Background<T> {
    fn default() -> Self {
        Self(None)
    }
}

/// Le thread s'est arrêté sans rendre de résultat.
#[derive(Debug, PartialEq)]
pub struct Interrupted;

impl<T: Send + 'static> Background<T> {
    pub fn is_running(&self) -> bool {
        self.0.is_some()
    }

    /// Lance `work`, puis demande une nouvelle image. Remplace le travail en cours s'il y en a un.
    pub fn start(&mut self, ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
        self.0 = Some(rx);
    }

    /// Résultat du travail, rendu une seule fois.
    pub fn poll(&mut self) -> Option<Result<T, Interrupted>> {
        let result = match self.0.as_ref()?.try_recv() {
            Ok(value) => Ok(value),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(Interrupted),
        };
        self.0 = None;
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait<T: Send + 'static>(task: &mut Background<T>) -> Result<T, Interrupted> {
        loop {
            if let Some(result) = task.poll() {
                return result;
            }
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_result_is_delivered_once_and_a_crash_is_reported() {
        let ctx = egui::Context::default();
        let mut task = Background::default();
        assert_eq!(task.poll(), None);

        task.start(&ctx, || 7);
        assert!(task.is_running());
        assert_eq!(wait(&mut task), Ok(7));
        assert!(!task.is_running());
        assert_eq!(task.poll(), None);

        task.start(&ctx, || panic!("arrêt voulu par le test"));
        assert_eq!(wait(&mut task), Err(Interrupted));
        assert!(!task.is_running());
    }
}
