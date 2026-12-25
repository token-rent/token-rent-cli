use serde::{Deserialize, Serialize};

/// Token usage reported by the upstream CLI / model.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
}

/// Pricing per 1,000,000 tokens in micro-USD (1 USD = 1_000_000 micro-USD).
/// Using integer micro-USD avoids floating-point rounding drift in ledgers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelPricing {
    /// Micro-USD per 1M input tokens (e.g., $3.00 = 3_000_000).
    pub input_per_million_micro_usd: u64,
    /// Micro-USD per 1M cache-read tokens (e.g., $0.30 = 300_000).
    pub cache_read_per_million_micro_usd: u64,
    /// Micro-USD per 1M output tokens (e.g., $15.00 = 15_000_000).
    pub output_per_million_micro_usd: u64,
}

/// Platform billing parameters for Phase 1 (Pay-as-you-go direct split).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct BillingConfig {
    /// Discount multiplier applied to official baseline price for consumers, in basis points.
    /// e.g., 6000 = 60% of official price (40% cheaper than direct API).
    pub consumer_discount_bps: u64,
    /// Platform take rate in basis points (e.g., 1200 = 12%).
    pub platform_fee_bps: u64,
}

impl Default for BillingConfig {
    fn default() -> Self {
        Self {
            consumer_discount_bps: 6_000, // 60% of official price
            platform_fee_bps: 1_200,      // 12% platform fee
        }
    }
}

/// Provider quality metrics over rolling 24h window.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ProviderQuality {
    /// Success rate in basis points (0..=10_000).
    pub success_rate_bps: u64,
    /// Average time-to-first-token in milliseconds.
    pub avg_ttft_ms: u64,
}

impl ProviderQuality {
    /// Computes quality multiplier Q_p in basis points, clamped to [8_500, 10_500] (0.85x..1.05x).
    pub fn multiplier_bps(&self) -> u64 {
        // Base 10_000 (1.00x).
        // Penalty if success rate < 98%: -100 bps per 1% drop.
        let reliability_penalty = if self.success_rate_bps < 9_800 {
            (9_800 - self.success_rate_bps) * 100 / 100
        } else {
            0
        };

        // Latency bonus/penalty relative to 2000ms TTFT.
        let latency_delta: i64 = if self.avg_ttft_ms <= 800 {
            500 // +5% bonus for fast nodes
        } else if self.avg_ttft_ms <= 2_000 {
            0
        } else if self.avg_ttft_ms <= 5_000 {
            -500 // -5% penalty
        } else {
            -1_000 // -10% penalty
        };

        let raw = 10_000_i64 - (reliability_penalty as i64) + latency_delta;
        raw.clamp(8_500, 10_500) as u64
    }
}

/// Settlement result for a single completed request (all amounts in micro-USD).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settlement {
    /// Official baseline value V_i in micro-USD.
    pub baseline_micro_usd: u64,
    /// Amount charged to the consumer in micro-USD.
    pub consumer_charge_micro_usd: u64,
    /// Amount earned by the provider in micro-USD.
    pub provider_earn_micro_usd: u64,
    /// Net amount retained by the platform (base fee + quality delta) in micro-USD.
    pub platform_earn_micro_usd: u64,
    /// Quality multiplier applied (in bps).
    pub quality_multiplier_bps: u64,
}

/// Calculates Pay-as-you-go direct split settlement:
/// - V_i = (T_in * P_in + T_cache * P_cache + T_out * P_out) / 1_000_000
/// - Consumer_Paid = V_i * consumer_discount_bps / 10_000
/// - Provider_Base = Consumer_Paid * (10_000 - platform_fee_bps) / 10_000
/// - Provider_Earn = min(Consumer_Paid, Provider_Base * Q_p / 10_000)
/// - Platform_Earn = Consumer_Paid - Provider_Earn
pub fn calculate_settlement(
    usage: TokenUsage,
    pricing: ModelPricing,
    quality: ProviderQuality,
    config: BillingConfig,
) -> Settlement {
    let numerator: u128 = (usage.input_tokens as u128) * (pricing.input_per_million_micro_usd as u128)
        + (usage.cache_read_tokens as u128) * (pricing.cache_read_per_million_micro_usd as u128)
        + (usage.output_tokens as u128) * (pricing.output_per_million_micro_usd as u128);

    // Round up to at least 1 micro-USD if any token was consumed.
    let baseline = if numerator == 0 {
        0
    } else {
        ((numerator + 999_999) / 1_000_000) as u64
    };

    let consumer_charge = ((baseline as u128 * config.consumer_discount_bps as u128) / 10_000) as u64;
    let provider_share_bps = 10_000_u64.saturating_sub(config.platform_fee_bps);
    let provider_base = ((consumer_charge as u128 * provider_share_bps as u128) / 10_000) as u64;

    let q_bps = quality.multiplier_bps();
    let provider_earn_raw = ((provider_base as u128 * q_bps as u128) / 10_000) as u64;
    // Never pay provider more than what the consumer paid.
    let provider_earn = provider_earn_raw.min(consumer_charge);
    let platform_earn = consumer_charge.saturating_sub(provider_earn);

    Settlement {
        baseline_micro_usd: baseline,
        consumer_charge_micro_usd: consumer_charge,
        provider_earn_micro_usd: provider_earn,
        platform_earn_micro_usd: platform_earn,
        quality_multiplier_bps: q_bps,
    }
}

/// Default baseline pricing table for common coding models.
pub fn default_pricing(model: &str) -> ModelPricing {
    let m = model.to_lowercase();
    if m.contains("opus") {
        ModelPricing {
            input_per_million_micro_usd: 15_000_000,
            cache_read_per_million_micro_usd: 1_500_000,
            output_per_million_micro_usd: 75_000_000,
        }
    } else if m.contains("sonnet") || m.contains("claude") {
        ModelPricing {
            input_per_million_micro_usd: 3_000_000,
            cache_read_per_million_micro_usd: 300_000,
            output_per_million_micro_usd: 15_000_000,
        }
    } else if m.contains("codex") || m.contains("gpt-5") || m.contains("o3") {
        ModelPricing {
            input_per_million_micro_usd: 2_500_000,
            cache_read_per_million_micro_usd: 250_000,
            output_per_million_micro_usd: 10_000_000,
        }
    } else if m.contains("antigravity") || m.contains("agy") || m.contains("gemini") {
        ModelPricing {
            input_per_million_micro_usd: 1_250_000,
            cache_read_per_million_micro_usd: 125_000,
            output_per_million_micro_usd: 10_000_000,
        }
    } else {
        // Fallback conservative coding model baseline
        ModelPricing {
            input_per_million_micro_usd: 2_000_000,
            cache_read_per_million_micro_usd: 200_000,
            output_per_million_micro_usd: 8_000_000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pay_as_you_go_settlement_normal_node() {
        let usage = TokenUsage {
            input_tokens: 10_000,
            cache_read_tokens: 50_000,
            output_tokens: 2_000,
        };
        let pricing = default_pricing("claude-sonnet-4");
        let quality = ProviderQuality {
            success_rate_bps: 9_950,
            avg_ttft_ms: 1_200, // Q_p = 1.00x
        };
        let cfg = BillingConfig::default(); // 60% discount, 12% platform fee

        let s = calculate_settlement(usage, pricing, quality, cfg);
        // Baseline: (10k*3 + 50k*0.3 + 2k*15) / 1M = 0.03 + 0.015 + 0.03 = $0.075 = 75_000 micro-USD
        assert_eq!(s.baseline_micro_usd, 75_000);
        // Consumer pays 60% = 45_000 micro-USD ($0.045)
        assert_eq!(s.consumer_charge_micro_usd, 45_000);
        // Provider gets 88% of 45_000 = 39_600 micro-USD
        assert_eq!(s.provider_earn_micro_usd, 39_600);
        // Platform gets 12% = 5_400 micro-USD
        assert_eq!(s.platform_earn_micro_usd, 5_400);
        assert_eq!(
            s.provider_earn_micro_usd + s.platform_earn_micro_usd,
            s.consumer_charge_micro_usd
        );
    }

    #[test]
    fn test_fast_node_bonus_and_slow_node_penalty() {
        let usage = TokenUsage {
            input_tokens: 100_000,
            cache_read_tokens: 0,
            output_tokens: 10_000,
        };
        let pricing = default_pricing("codex");
        let cfg = BillingConfig::default();

        let fast = calculate_settlement(
            usage,
            pricing,
            ProviderQuality {
                success_rate_bps: 9_990,
                avg_ttft_ms: 500,
            },
            cfg,
        );
        let slow = calculate_settlement(
            usage,
            pricing,
            ProviderQuality {
                success_rate_bps: 9_200,
                avg_ttft_ms: 6_000,
            },
            cfg,
        );

        assert_eq!(fast.quality_multiplier_bps, 10_500);
        assert_eq!(slow.quality_multiplier_bps, 8_500);
        assert!(fast.provider_earn_micro_usd > slow.provider_earn_micro_usd);
    }
}
