import { apiFetch } from "./client";

export type FeatureFlags = {
  regime_router: boolean;
  decoupled_exit_engine: boolean;
  execution_policy: boolean;
};

export type FeatureFlagOverrides = {
  regime_router: boolean;
  decoupled_exit_engine: boolean;
  execution_policy: boolean;
};

export type FeatureFlagsSnapshot = {
  flags: FeatureFlags;
  configured: FeatureFlags;
  env_overrides: FeatureFlagOverrides;
};

export type UpdateFeatureFlagsRequest = {
  regime_router?: boolean;
  decoupled_exit_engine?: boolean;
  execution_policy?: boolean;
};

export const featureKeys = {
  all: ["features"] as const,
};

export function getFeatureFlags(): Promise<FeatureFlagsSnapshot> {
  return apiFetch<FeatureFlagsSnapshot>("/api/settings/features");
}

export function updateFeatureFlags(
  body: UpdateFeatureFlagsRequest,
): Promise<FeatureFlagsSnapshot> {
  return apiFetch<FeatureFlagsSnapshot>("/api/settings/features", {
    method: "PUT",
    body: JSON.stringify(body),
  });
}
