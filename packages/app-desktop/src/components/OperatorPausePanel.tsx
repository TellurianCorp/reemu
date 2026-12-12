import {
  Badge,
  Body1,
  Body1Strong,
  Button,
  Caption1,
  MessageBar,
  MessageBarBody,
  ProgressBar,
  makeStyles,
  tokens,
} from "@fluentui/react-components";
import {
  CheckmarkCircleRegular,
  SaveArrowRightRegular,
  WarningRegular,
} from "@fluentui/react-icons";
import { useMutation, useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  onOperatorProgress,
  operatorStatus,
  operatorWriteActiveSave,
  type OperatorProgressDto,
} from "../lib/tauri";
import { errorToast, sysToast } from "../lib/toast";
import { useToastStore } from "../stores/useToastStore";

const useStyles = makeStyles({
  root: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalM,
  },
  card: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalS,
    padding: tokens.spacingHorizontalM,
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: "var(--reemuSurface2)",
    boxShadow: "inset 0 0 0 1px var(--reemuCardStroke)",
  },
  row: {
    display: "flex",
    alignItems: "center",
    justifyContent: "space-between",
    gap: tokens.spacingHorizontalS,
    flexWrap: "wrap",
  },
  muted: {
    color: tokens.colorNeutralForeground3,
  },
  actions: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalS,
  },
  confirmRow: {
    display: "flex",
    gap: tokens.spacingHorizontalS,
    flexWrap: "wrap",
  },
});

export function OperatorPausePanel({ open }: { open: boolean }) {
  const { t } = useTranslation();
  const s = useStyles();
  const push = useToastStore((st) => st.push);
  const [confirming, setConfirming] = useState(false);
  const [progress, setProgress] = useState<OperatorProgressDto | null>(null);

  const status = useQuery({
    queryKey: ["operator-status"],
    queryFn: operatorStatus,
    enabled: open,
    retry: false,
  });

  useEffect(() => {
    if (!open) return;
    return onOperatorProgress((p) => {
      if (p.phase === "writingSave") setProgress(p);
    });
  }, [open]);

  const writeSave = useMutation({
    mutationFn: () => operatorWriteActiveSave(true),
    onSuccess: (res) => {
      setConfirming(false);
      setProgress(null);
      push(
        sysToast(
          t("operator.pause.writeSuccess", { bytes: res.bytesWritten }),
          "Success",
        ),
      );
    },
    onError: (e) => {
      setProgress(null);
      push(errorToast(e, "operator"));
    },
  });

  const active = status.data?.activePlay;
  if (!active) {
    return (
      <div className={s.root}>
        <Caption1 className={s.muted}>{t("operator.pause.noActiveSession")}</Caption1>
      </div>
    );
  }

  return (
    <div className={s.root}>
      <div className={s.card}>
        <div className={s.row}>
          <Body1Strong>{active.title}</Body1Strong>
          <Badge appearance="tint" color="brand">
            {active.systemId.toUpperCase()}
          </Badge>
        </div>
        <Caption1 className={s.muted}>
          {t("operator.pause.romCrc", { crc: active.romCrc32 })}
        </Caption1>
        {active.peripheralsActive && (
          <Badge appearance="tint" color="success" icon={<CheckmarkCircleRegular />}>
            {t("operator.pause.peripheralsOn")}
          </Badge>
        )}
        <Caption1 className={s.muted}>{t("operator.pause.workingCopyNote")}</Caption1>
      </div>

      {!active.hasSave ? (
        <Caption1 className={s.muted}>{t("operator.pause.noSaveChip")}</Caption1>
      ) : !active.saveWritable ? (
        <MessageBar intent="warning">
          <MessageBarBody>{t("operator.pause.notWritable")}</MessageBarBody>
        </MessageBar>
      ) : (
        <div className={s.actions}>
          {writeSave.isPending && (
            <div className={s.card}>
              <Body1>{t("operator.progress.writingSave")}</Body1>
              <ProgressBar
                value={
                  progress && progress.total > 0
                    ? Math.min(1, progress.done / progress.total)
                    : undefined
                }
              />
              <Caption1 className={s.muted}>{t("operator.warnings.doNotUnplug")}</Caption1>
            </div>
          )}

          {confirming ? (
            <div className={s.card}>
              <MessageBar intent="warning" icon={<WarningRegular />}>
                <MessageBarBody>{t("operator.pause.confirmWriteBody")}</MessageBarBody>
              </MessageBar>
              <div className={s.confirmRow}>
                <Button
                  appearance="primary"
                  icon={<SaveArrowRightRegular />}
                  disabled={writeSave.isPending}
                  onClick={() => writeSave.mutate()}
                >
                  {t("operator.pause.confirmWriteYes")}
                </Button>
                <Button
                  appearance="secondary"
                  disabled={writeSave.isPending}
                  onClick={() => setConfirming(false)}
                >
                  {t("common.cancel")}
                </Button>
              </div>
            </div>
          ) : (
            <Button
              appearance="primary"
              icon={<SaveArrowRightRegular />}
              disabled={writeSave.isPending}
              onClick={() => setConfirming(true)}
            >
              {t("operator.pause.writeSaveBtn")}
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
