use crate::LimitsConfig;
use crate::model_store::ModelState;
use crate::priority::PriorityTier;
use crate::resource::{PressureLevel, ResourceSnapshot};
use crate::trace::{ExecutionMode, ExecutionPlan, ReasonCode};

/// Input to the planner describing the incoming request shape.
#[derive(Debug)]
pub struct PlannerInput {
    pub prompt_chars: usize,
    pub requested_max_new_tokens: Option<usize>,
    pub engine_preference: Option<String>,
    /// Model residency state — affects cold-start estimation and token clamping.
    pub model_state: Option<ModelState>,
}

/// Planner configuration controlling safe-mode thresholds.
#[derive(Debug, Clone)]
pub struct PlannerThresholds {
    pub safe_mode_mem_available_mb: u64,
    pub safe_mode_token_clamp_factor: f64,
    pub heavy_request_prompt_chars: usize,
}

impl Default for PlannerThresholds {
    fn default() -> Self {
        Self {
            safe_mode_mem_available_mb: 1500,
            safe_mode_token_clamp_factor: 0.5,
            heavy_request_prompt_chars: 8000,
        }
    }
}

/// Stateless planner that computes an execution plan from request + resource state.
pub struct Planner {
    thresholds: PlannerThresholds,
}

impl Planner {
    pub fn new(thresholds: PlannerThresholds) -> Self {
        Self { thresholds }
    }

    /// Compute an execution plan given the current resource snapshot and request.
    pub fn plan(
        &self,
        input: &PlannerInput,
        snapshot: &ResourceSnapshot,
        limits: &LimitsConfig,
        default_engine: &str,
    ) -> ExecutionPlan {
        let mut reasons = Vec::new();
        let mut mode = ExecutionMode::Normal;

        let under_pressure = matches!(
            snapshot.pressure_level,
            PressureLevel::Yellow | PressureLevel::Red
        );

        if snapshot.pressure_level == PressureLevel::Red
            || snapshot.mem_available_mb < self.thresholds.safe_mode_mem_available_mb
        {
            mode = ExecutionMode::Safe;
        }

        if snapshot.swap_delta_mb > 0 {
            reasons.push(ReasonCode::SwapRising);
            if mode == ExecutionMode::Normal {
                mode = ExecutionMode::Safe;
            }
        }

        if snapshot.mem_available_mb < self.thresholds.safe_mode_mem_available_mb {
            reasons.push(ReasonCode::MemLow);
        }

        let base_max = input
            .requested_max_new_tokens
            .unwrap_or(limits.default_max_new_tokens)
            .min(limits.max_new_tokens_hard);

        let effective_max = if mode == ExecutionMode::Safe {
            let clamped = (base_max as f64 * self.thresholds.safe_mode_token_clamp_factor) as usize;
            let clamped = clamped.max(1);
            if clamped < base_max {
                reasons.push(ReasonCode::CapClamped);
            }
            clamped
        } else {
            base_max
        };

        if under_pressure && input.prompt_chars > self.thresholds.heavy_request_prompt_chars {
            reasons.push(ReasonCode::HeavyRequestRejected);
        }

        let selected_engine = input
            .engine_preference
            .clone()
            .unwrap_or_else(|| default_engine.to_string());

        // When the model is cold under pressure, clamp tokens further
        let effective_max = if under_pressure
            && matches!(input.model_state, Some(ModelState::Cold))
            && mode == ExecutionMode::Safe
        {
            let cold_clamped = effective_max / 2;
            let cold_clamped = cold_clamped.max(1);
            if cold_clamped < effective_max {
                reasons.push(ReasonCode::ModelColdStart);
            }
            cold_clamped
        } else {
            effective_max
        };

        let fallback_allowed = mode == ExecutionMode::Normal;

        ExecutionPlan {
            mode,
            effective_max_new_tokens: effective_max,
            selected_engine,
            fallback_allowed,
            reason_codes: reasons,
            priority: PriorityTier::Normal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::PressureLevel;

    fn normal_snapshot() -> ResourceSnapshot {
        ResourceSnapshot {
            captured_at: "2026-03-23T12:00:00Z".to_string(),
            mem_available_mb: 8000,
            mem_total_mb: 16384,
            swap_used_mb: 0,
            swap_delta_mb: 0,
            pressure_level: PressureLevel::Green,
            native_pressure: None,
            gpu_available_mb: None,
        }
    }

    fn pressure_snapshot() -> ResourceSnapshot {
        ResourceSnapshot {
            captured_at: "2026-03-23T12:00:00Z".to_string(),
            mem_available_mb: 1000,
            mem_total_mb: 16384,
            swap_used_mb: 500,
            swap_delta_mb: 200,
            pressure_level: PressureLevel::Red,
            native_pressure: None,
            gpu_available_mb: None,
        }
    }

    fn limits() -> LimitsConfig {
        LimitsConfig {
            max_prompt_chars: 12000,
            default_max_new_tokens: 256,
            max_new_tokens_hard: 1024,
        }
    }

    #[test]
    fn normal_plan_no_clamping() {
        let planner = Planner::new(PlannerThresholds::default());
        let input = PlannerInput {
            prompt_chars: 100,
            requested_max_new_tokens: Some(256),
            engine_preference: None,
            model_state: None,
        };
        let plan = planner.plan(&input, &normal_snapshot(), &limits(), "ollama");
        assert_eq!(plan.mode, ExecutionMode::Normal);
        assert_eq!(plan.effective_max_new_tokens, 256);
        assert!(plan.reason_codes.is_empty());
        assert!(plan.fallback_allowed);
    }

    #[test]
    fn safe_mode_clamps_tokens() {
        let planner = Planner::new(PlannerThresholds::default());
        let input = PlannerInput {
            prompt_chars: 100,
            requested_max_new_tokens: Some(256),
            engine_preference: None,
            model_state: None,
        };
        let plan = planner.plan(&input, &pressure_snapshot(), &limits(), "ollama");
        assert_eq!(plan.mode, ExecutionMode::Safe);
        assert!(plan.effective_max_new_tokens < 256);
        assert!(plan.reason_codes.contains(&ReasonCode::CapClamped));
        assert!(plan.reason_codes.contains(&ReasonCode::MemLow));
        assert!(!plan.fallback_allowed);
    }

    #[test]
    fn heavy_request_flagged_under_pressure() {
        let planner = Planner::new(PlannerThresholds::default());
        let input = PlannerInput {
            prompt_chars: 10000,
            requested_max_new_tokens: Some(256),
            engine_preference: None,
            model_state: None,
        };
        let snap = ResourceSnapshot {
            pressure_level: PressureLevel::Yellow,
            mem_available_mb: 1800,
            swap_delta_mb: 50,
            ..normal_snapshot()
        };
        let plan = planner.plan(&input, &snap, &limits(), "ollama");
        assert!(
            plan.reason_codes
                .contains(&ReasonCode::HeavyRequestRejected)
        );
    }

    #[test]
    fn engine_preference_honored() {
        let planner = Planner::new(PlannerThresholds::default());
        let input = PlannerInput {
            prompt_chars: 100,
            requested_max_new_tokens: None,
            engine_preference: Some("llama_cpp".to_string()),
            model_state: None,
        };
        let plan = planner.plan(&input, &normal_snapshot(), &limits(), "ollama");
        assert_eq!(plan.selected_engine, "llama_cpp");
    }

    #[test]
    fn respects_hard_max_even_in_normal() {
        let planner = Planner::new(PlannerThresholds::default());
        let input = PlannerInput {
            prompt_chars: 100,
            requested_max_new_tokens: Some(99999),
            engine_preference: None,
            model_state: None,
        };
        let plan = planner.plan(&input, &normal_snapshot(), &limits(), "ollama");
        assert_eq!(plan.effective_max_new_tokens, 1024);
    }

    #[test]
    fn cold_model_under_pressure_clamps_further() {
        let planner = Planner::new(PlannerThresholds::default());
        let input = PlannerInput {
            prompt_chars: 100,
            requested_max_new_tokens: Some(256),
            engine_preference: None,
            model_state: Some(ModelState::Cold),
        };
        let plan = planner.plan(&input, &pressure_snapshot(), &limits(), "ollama");
        assert_eq!(plan.mode, ExecutionMode::Safe);
        assert!(
            plan.effective_max_new_tokens < 128,
            "cold model under pressure should be clamped harder, got {}",
            plan.effective_max_new_tokens
        );
        assert!(plan.reason_codes.contains(&ReasonCode::ModelColdStart));
    }

    #[test]
    fn hot_model_under_pressure_normal_safe_clamp() {
        let planner = Planner::new(PlannerThresholds::default());
        let input = PlannerInput {
            prompt_chars: 100,
            requested_max_new_tokens: Some(256),
            engine_preference: None,
            model_state: Some(ModelState::Hot),
        };
        let plan = planner.plan(&input, &pressure_snapshot(), &limits(), "ollama");
        assert_eq!(plan.mode, ExecutionMode::Safe);
        assert!(
            plan.effective_max_new_tokens >= 128,
            "hot model should get normal safe-mode clamp, got {}",
            plan.effective_max_new_tokens
        );
    }
}
