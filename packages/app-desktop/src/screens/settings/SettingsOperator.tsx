import {
  Button,
  Caption1,
  makeStyles,
  tokens,
} from "@fluentui/react-components";
import { OpenRegular } from "@fluentui/react-icons";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router-dom";
import { LoadingState } from "../../components/EmptyState";
import { BlockGroup, SelectBlock, ToggleBlock } from "../../components/SettingBlock";
import {
  operatorGetPrefs,
  operatorSetPrefs,
  operatorStatus,
  type OperatorPrefsDto,
} from "../../lib/tauri";
import { errorToast } from "../../lib/toast";
import { useToastStore } from "../../stores/useToastStore";

const OPERATOR_PREFS_KEY = ["operator-prefs"] as const;

const useStyles = makeStyles({
  root: {
    display: "flex",
    flexDirection: "column",
    rowGap: tokens.spacingVerticalXXL,
  },
  hint: {
    color: tokens.colorNeutralForeground3,
  },
  row: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalM,
    flexWrap: "wrap",
  },
});

export function SettingsOperator() {
  const { t } = useTranslation();
  const s = useStyles();
  const navigate = useNavigate();
  const qc = useQueryClient();
  const push = useToastStore((st) => st.push);

  const prefs = useQuery({
    queryKey: OPERATOR_PREFS_KEY,
    queryFn: operatorGetPrefs,
    retry: false,
  });

  const status = useQuery({
    queryKey: ["operator-status"],
    queryFn: operatorStatus,
    retry: false,
  });

  const saveMut = useMutation({
    mutationFn: (next: OperatorPrefsDto) => operatorSetPrefs(next),
    onSuccess: (saved) => {
      qc.setQueryData(OPERATOR_PREFS_KEY, saved);
    },
    onError: (e) => push(errorToast(e, "operator")),
  });

  const portOptions = useMemo(() => {
    const base = [{ value: "", label: t("operator.settings.portAuto") }];
    for (const p of status.data?.detectedPorts ?? []) {
      base.push({
        value: p.portName,
        label: p.product ? `${p.portName} (${p.product})` : p.portName,
      });
    }
    return base;
  }, [status.data?.detectedPorts, t]);

  if (prefs.isLoading || !prefs.data) return <LoadingState />;

  const current = prefs.data;
  const update = (patch: Partial<OperatorPrefsDto>) => {
    saveMut.mutate({ ...current, ...patch });
  };

  return (
    <div className={s.root}>
      <BlockGroup title={t("operator.settings.hubGroup")}>
        <div className={s.row}>
          <Button
            appearance="primary"
            icon={<OpenRegular />}
            onClick={() => navigate("/operator")}
          >
            {t("operator.home.openHub")}
          </Button>
          <Caption1 className={s.hint}>
            {status.data?.connected
              ? t("operator.settings.connectedLine", {
                  device: status.data.deviceName ?? "Operator",
                  firmware: status.data.firmware ?? "-",
                })
              : t("operator.settings.disconnectedLine")}
          </Caption1>
        </div>
      </BlockGroup>

      <BlockGroup title={t("operator.settings.behaviorGroup")}>
        <ToggleBlock
          label={t("operator.settings.autoBackupTitle")}
          description={t("operator.settings.autoBackupDesc")}
          checked={current.autoBackupOnPlay}
          onChange={(v) => update({ autoBackupOnPlay: v })}
        />
        <ToggleBlock
          label={t("operator.settings.peripheralsTitle")}
          description={t("operator.settings.peripheralsDesc")}
          checked={current.enablePeripherals}
          onChange={(v) => update({ enablePeripherals: v })}
        />
        <ToggleBlock
          label={t("operator.settings.ledTitle")}
          description={t("operator.settings.ledDesc")}
          checked={current.ledFeedback}
          onChange={(v) => update({ ledFeedback: v })}
        />
        <SelectBlock
          label={t("operator.settings.portTitle")}
          description={t("operator.settings.portDesc")}
          value={current.preferredPort ?? ""}
          options={portOptions}
          onChange={(v) => update({ preferredPort: v || null })}
        />
      </BlockGroup>
    </div>
  );
}
