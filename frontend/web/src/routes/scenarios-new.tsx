import { useState } from "react";
import { useNavigate } from "react-router-dom";
import { useMutation, useQueryClient } from "@tanstack/react-query";

import { ApiError } from "@/api/client";
import { useAlpacaAssets } from "@/api/assets";
import { createScenario, scenarioKeys } from "@/api/scenarios";
import { AssetPicker } from "@/components/AssetPicker";
import { ScenarioForm, type ScenarioFormDraft } from "@/components/scenario/ScenarioForm";
import { Topbar } from "@/components/shell/Topbar";
import { WizardPreviewChartV2Container } from "@/components/chart/v2/surfaces/WizardPreviewChartV2Container";

const DEFAULT_DRAFT: ScenarioFormDraft = {
  from: "",
  to: "",
  granularity: "1h",
  data_source: "alpaca",
};

export function ScenariosNewRoute() {
  const navigate = useNavigate();
  const qc = useQueryClient();
  const [error, setError] = useState<string | undefined>(undefined);
  const [draft, setDraft] = useState<ScenarioFormDraft>(DEFAULT_DRAFT);
  const [previewAsset, setPreviewAsset] = useState("BTC");
  const alpacaAssets = useAlpacaAssets();

  const m = useMutation({
    mutationFn: createScenario,
    onSuccess: (s) => {
      qc.invalidateQueries({ queryKey: scenarioKeys.all });
      navigate(`/scenarios/${s.id}`);
    },
    onError: (err) => {
      setError(err instanceof ApiError ? err.message : String(err));
    },
  });

  return (
    <>
      <Topbar title="New scenario" sub="" />
      <div className="px-6 py-5 max-w-3xl space-y-4">
        <ScenarioForm
          submitting={m.isPending}
          error={error}
          onDraftChange={setDraft}
          onSubmit={(req) => {
            setError(undefined);
            m.mutate(req);
          }}
          onCancel={() => navigate("/scenarios")}
        />
        <div className="space-y-2 pt-2">
          <div className="flex items-center justify-between gap-3">
            <span className="text-[12px] text-text-3">Chart preview asset</span>
            {alpacaAssets.isPending ? (
              <span className="text-[12px] text-text-3">Loading assets…</span>
            ) : (
              <AssetPicker
                assets={alpacaAssets.data}
                value={previewAsset}
                onChange={setPreviewAsset}
                showOrderlyOnlyBadge={false}
                placeholder="Search assets…"
                className="w-40"
              />
            )}
          </div>
          <WizardPreviewChartV2Container
            asset={previewAsset}
            from={draft.from}
            to={draft.to}
            granularity={draft.granularity}
            data_source={draft.data_source}
            includeBaseline
          />
        </div>
      </div>
    </>
  );
}
