use crate::game::encounter::CatchOutcome;
use crate::game::evolution::PendingEvolution;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct EvolutionAnimation {
    pub pending: PendingEvolution,
    pub from_name: String,
    pub to_name: String,
    pub started_at: Instant,
    pub committed: bool,
}

impl EvolutionAnimation {
    pub fn new(pending: PendingEvolution, from_name: String, to_name: String) -> Self {
        Self {
            pending,
            from_name,
            to_name,
            started_at: Instant::now(),
            committed: false,
        }
    }

    pub fn elapsed_ms(&self) -> u128 {
        self.started_at.elapsed().as_millis()
    }

    /// True during the flashing phase when the user can still cancel with `[b]`.
    pub fn is_cancellable(&self) -> bool {
        !self.committed && self.elapsed_ms() < 2300
    }

    /// True once the flashing completes and it's time to commit the evolution into SQLite.
    pub fn ready_to_commit(&self) -> bool {
        !self.committed && self.elapsed_ms() >= 2300
    }

    pub fn is_finished(&self) -> bool {
        self.committed && self.elapsed_ms() >= 4200
    }

    /// Returns (species_id_to_draw, optional_silhouette_rgb, status_caption).
    pub fn current_frame(&self) -> (u16, Option<(u8, u8, u8)>, String) {
        let ms = self.elapsed_ms();
        if ms < 2300 {
            // Accelerating retro GameBoy silhouette flash
            let period = if ms < 900 {
                260
            } else if ms < 1700 {
                160
            } else {
                95
            };
            let step = (ms / period) % 4;
            let (id, sil) = match step {
                0 => (self.pending.from_species_id, None),
                1 => (self.pending.from_species_id, Some((255, 255, 255))),
                2 => (self.pending.to_species_id, Some((255, 255, 255))),
                _ => (self.pending.to_species_id, Some((250, 224, 120))),
            };
            (
                id,
                sil,
                format!("What? {} is evolving!", self.from_name),
            )
        } else {
            (
                self.pending.to_species_id,
                None,
                format!("Evolved into {}!", self.to_name),
            )
        }
    }
}

#[derive(Debug, Clone)]
pub struct CatchAnimation {
    pub outcome: CatchOutcome,
    pub species_name: String,
    pub started_at: Instant,
}

impl CatchAnimation {
    pub fn new(outcome: CatchOutcome, species_name: String) -> Self {
        Self {
            outcome,
            species_name,
            started_at: Instant::now(),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.started_at.elapsed() >= Duration::from_millis(3000)
    }

    /// Returns (x_wobble_cols, caption, is_reveal_phase).
    pub fn current_frame(&self) -> (i8, String, bool) {
        let ms = self.started_at.elapsed().as_millis();
        let wobble_end = (self.outcome.shakes as u128).max(1) * 550;
        if ms < wobble_end {
            let phase = (ms % 550) / 130;
            let x = match phase {
                0 => -2,
                1 => 2,
                2 => -1,
                _ => 0,
            };
            let shake_num = (ms / 550) + 1;
            let dots = ".".repeat(shake_num as usize);
            (x, format!("Wobble{dots}"), false)
        } else if self.outcome.caught {
            (
                0,
                format!("*Click!* Gotcha! {} caught!", self.species_name),
                true,
            )
        } else if self.outcome.fled {
            (0, format!("Oh no! {} fled!", self.species_name), true)
        } else {
            (
                0,
                format!("{} broke free! Try again!", self.species_name),
                true,
            )
        }
    }
}
