import {
  Badge,
  Body1,
  Body1Strong,
  Button,
  Caption1,
  Checkbox,
  MessageBar,
  MessageBarBody,
  ProgressBar,
  Subtitle2,
  Title2,
  makeStyles,
  tokens,
} from "@fluentui/react-components";
import {
  ArrowClockwiseRegular,
  ArrowDownloadRegular,
  ArrowLeftRegular,
  ArrowUploadRegular,
  ClockRegular,
  DeveloperBoardRegular,
  DismissRegular,
  LightbulbRegular,
  PlayRegular,
  SettingsRegular,
  WarningRegular,
} from "@fluentui/react-icons";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router-dom";
import { SelectBlock } from "../components/SettingBlock";
import { navigateBack } from "../lib/focusNav";
import {
  onOperatorProgress,
  operatorBackupCartridge,
  operatorCancel,
  operatorListBackups,
  operatorPlayCartridge,
  operatorReadRtc,
  operatorRestoreSaveFile,
  operatorSetLed,
  operatorStatus,
  operatorSyncRtc,
  type OperatorProgressDto,
} from "../lib/tauri";
import { errorToast, sysToast } from "../lib/toast";
import { useToastStore } from "../stores/useToastStore";
import { useConsoleHubStyles } from "../styles/consoleHub";
import { OPERATOR_CARTRIDGE_ROM_ID } from "./play/useLaunchInfo";

const useLocalStyles = makeStyles({
  gridTwo: {
    display: "grid",
    gridTemplateColumns: "repeat(auto-fit, minmax(320px, 1fr))",
    gap: tokens.spacingHorizontalL,
  },
  panel: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalM,
    padding: tokens.spacingHorizontalXL,
    borderRadius: tokens.borderRadiusLarge,
    backgroundColor: "var(--reemuSurface1)",
    boxShadow: "inset 0 0 0 1px var(--reemuCardStroke)",
    ["--colorNeutralBackground2" as string]: "var(--reemuSurface2)",
    ["--colorNeutralBackground3" as string]: "var(--reemuSurface3)",
  },
  panelHeader: {
    display: "flex",
    alignItems: "center",
    justifyContent: "space-between",
    gap: tokens.spacingHorizontalM,
    flexWrap: "wrap",
  },
  buttonRow: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalS,
    flexWrap: "wrap",
  },
  badgeRow: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalS,
    flexWrap: "wrap",
  },
  muted: {
    color: tokens.colorNeutralForeground3,
  },
  backupList: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalS,
  },
  backupRow: {
    display: "flex",
    alignItems: "center",
    justifyContent: "space-between",
    gap: tokens.spacingHorizontalM,
    padding: `${tokens.spacingVerticalS} ${tokens.spacingHorizontalM}`,
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: "var(--reemuSurface2)",
    flexWrap: "wrap",
  },
  confirmBox: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalS,
    padding: tokens.spacingHorizontalM,
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: "var(--reemuSurface2)",
    boxShadow: "inset 0 0 0 1px var(--reemuCardStroke)",
  },
});

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(bytes % (1024 * 1024) === 0 ? 0 : 2)} MiB`;
  }
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KiB`;
  return `${bytes} B`;
}

export function OperatorHub() {
  const { t } = useTranslation();
  const hub = useConsoleHubStyles();
  const s = useLocalStyles();
  const navigate = useNavigate();
  const qc = useQueryClient();
  const push = useToastStore((st) => st.push);

  const [selectedCore, setSelectedCore] = useState<string>("");
  const [importToLibrary, setImportToLibrary] = useState(true);
  const [progress, setProgress] = useState<OperatorProgressDto | null>(null);
  const [pendingRestorePath, setPendingRestorePath] = useState<string | null>(null);
  const [confirmRtcSync, setConfirmRtcSync] = useState(false);

  const status = useQuery({
    queryKey: ["operator-status"],
    queryFn: operatorStatus,
    refetchInterval: (q) => (q.state.status === "error" ? false : 4_000),
    retry: false,
  });

  const backups = useQuery({
    queryKey: ["operator-backups"],
    queryFn: operatorListBackups,
    retry: false,
  });

  useEffect(() => {
    return onOperatorProgress((p) => setProgress(p));
  }, []);

  const data = status.data;
  const cart = data?.cartridge ?? null;

  const coreOptions = useMemo(
    () => (cart?.availableCores ?? []).map((id) => ({ value: id, label: id })),
    [cart?.availableCores],
  );
  const effectiveCore =
    selectedCore && cart?.availableCores.includes(selectedCore)
      ? selectedCore
      : (cart?.recommendedCoreId ?? "");

  const playMut = useMutation({
    mutationFn: () => operatorPlayCartridge(effectiveCore || null),
    onSuccess: (res) => {
      setProgress(null);
      qc.invalidateQueries({ queryKey: ["operator-backups"] });
      navigate(`/play/${OPERATOR_CARTRIDGE_ROM_ID}`, {
        state: {
          coreId: res.coreId,
          romPath: OPERATOR_CARTRIDGE_ROM_ID,
          title: res.title,
          system: res.systemId,
          aspectRatio: res.aspectRatio,
        },
      });
    },
    onError: (e) => {
      setProgress(null);
      push(errorToast(e, "operator"));
    },
  });

  const backupMut = useMutation({
    mutationFn: (opts: { includeRom: boolean; includeSave: boolean }) =>
      operatorBackupCartridge({
        includeRom: opts.includeRom,
        includeSave: opts.includeSave,
        importToLibrary: opts.includeRom && importToLibrary,
      }),
    onSuccess: (res) => {
      setProgress(null);
      qc.invalidateQueries({ queryKey: ["operator-backups"] });
      if (res.importedRomId) {
        qc.invalidateQueries({ queryKey: ["roms"] });
      }
      push(
        sysToast(
          res.importedRomId
            ? t("operator.backup.successImported")
            : t("operator.backup.success"),
          "Success",
        ),
      );
    },
    onError: (e) => {
      setProgress(null);
      push(errorToast(e, "operator"));
    },
  });

  const restoreMut = useMutation({
    mutationFn: (path: string) => operatorRestoreSaveFile(path, true),
    onSuccess: (res) => {
      setProgress(null);
      setPendingRestorePath(null);
      qc.invalidateQueries({ queryKey: ["operator-backups"] });
      push(
        sysToast(
          t("operator.restore.success", { bytes: res.bytesWritten }),
          "Success",
        ),
      );
    },
    onError: (e) => {
      setProgress(null);
      push(errorToast(e, "operator"));
    },
  });

  const rtcReadMut = useMutation({
    mutationFn: operatorReadRtc,
    onError: (e) => push(errorToast(e, "operator")),
  });

  const rtcSyncMut = useMutation({
    mutationFn: () => operatorSyncRtc(true),
    onSuccess: (res) => {
      setConfirmRtcSync(false);
      rtcReadMut.reset();
      push(sysToast(t("operator.rtc.synced", { time: res.summary }), "Success"));
      void rtcReadMut.mutateAsync();
    },
    onError: (e) => push(errorToast(e, "operator")),
  });

  const ledMut = useMutation({
    mutationFn: (preset: string) => operatorSetLed(preset),
    onError: (e) => push(errorToast(e, "operator")),
  });

  const chooseRestoreFile = async () => {
    const picked = await openDialog({
      multiple: false,
      filters: [{ name: "Save", extensions: ["sav", "srm", "bin"] }],
    });
    if (typeof picked === "string" && picked.length > 0) {
      setPendingRestorePath(picked);
    }
  };

  const busy =
    playMut.isPending ||
    backupMut.isPending ||
    restoreMut.isPending ||
    Boolean(data?.busy);

  const canPlay =
    Boolean(data?.connected && !data.firmwareOutdated && cart?.headerValid && cart.romSize > 0 && effectiveCore);

  return (
    <div className={hub.page}>
      <div className={hub.topRow}>
        <Button
          appearance="secondary"
          className={hub.solidBtn}
          icon={<ArrowLeftRegular />}
          onClick={() => navigateBack(navigate)}
        >
          {t("common.back")}
        </Button>
        <div className={hub.topActions}>
          <Button
            appearance="secondary"
            className={hub.solidBtn}
            icon={<ArrowClockwiseRegular />}
            disabled={status.isFetching}
            onClick={() => void status.refetch()}
          >
            {t("operator.actions.refresh")}
          </Button>
          <Button
            appearance="secondary"
            className={hub.solidBtn}
            icon={<SettingsRegular />}
            onClick={() => navigate("/settings/operator")}
          >
            {t("operator.actions.settings")}
          </Button>
        </div>
      </div>

      {/* Hero de resumo (docs/design/console-hub-ux.md) */}
      <section className={hub.heroCard}>
        <div className={hub.heroHeader}>
          <div className={hub.heroIdentity}>
            <div className={hub.heroIconBadge} aria-hidden>
              <DeveloperBoardRegular />
            </div>
            <div className={hub.heroMeta}>
              <div className={hub.heroTitleLine}>
                <Title2>
                  {cart?.headerValid ? cart.title : (data?.deviceName ?? t("operator.title"))}
                </Title2>
                <Badge
                  appearance="tint"
                  color={
                    !data?.connected
                      ? "informative"
                      : data.firmwareOutdated
                        ? "warning"
                        : "success"
                  }
                >
                  {!data?.connected
                    ? t("operator.status.disconnected")
                    : data.firmwareOutdated
                      ? t("operator.status.outdated")
                      : t("operator.status.connected")}
                </Badge>
              </div>
              <Caption1 className={s.muted}>
                {data?.connected
                  ? t("operator.hero.deviceMeta", {
                      device: data.deviceName ?? "Operator",
                      serial: data.serial ?? "-",
                      firmware: data.firmware ?? "-",
                      port: data.portName ?? "-",
                    })
                  : t("operator.hero.connectHint")}
              </Caption1>
            </div>
          </div>

          <div className={s.buttonRow}>
            <Button
              appearance="primary"
              size="large"
              icon={<PlayRegular />}
              disabled={!canPlay || busy}
              onClick={() => playMut.mutate()}
            >
              {playMut.isPending ? t("operator.actions.loading") : t("operator.actions.play")}
            </Button>
          </div>
        </div>

        <div className={hub.statsGrid}>
          <div className={hub.statItem}>
            <Caption1 className={hub.statLabel}>{t("operator.metrics.device")}</Caption1>
            <Body1Strong className={hub.statValueRow}>
              {data?.deviceName ?? t("operator.metrics.none")}
            </Body1Strong>
          </div>
          <div className={hub.statItem}>
            <Caption1 className={hub.statLabel}>{t("operator.metrics.platform")}</Caption1>
            <Body1Strong className={hub.statValueRow}>
              {cart?.headerValid
                ? (cart.systemId ?? cart.platform).toUpperCase()
                : t("operator.metrics.empty")}
            </Body1Strong>
          </div>
          <div className={hub.statItem}>
            <Caption1 className={hub.statLabel}>{t("operator.metrics.romSize")}</Caption1>
            <Body1Strong className={hub.statValueRow}>
              {cart?.headerValid ? formatBytes(cart.romSize) : "-"}
            </Body1Strong>
          </div>
          <div className={hub.statItem}>
            <Caption1 className={hub.statLabel}>{t("operator.metrics.saveSize")}</Caption1>
            <Body1Strong className={hub.statValueRow}>
              {cart?.headerValid
                ? cart.saveSize > 0
                  ? formatBytes(cart.saveSize)
                  : t("operator.cart.noSave")
                : "-"}
            </Body1Strong>
          </div>
        </div>

        {data?.firmwareOutdated && (
          <MessageBar intent="warning">
            <MessageBarBody>{t("operator.warnings.firmwareOutdated")}</MessageBarBody>
          </MessageBar>
        )}

        {data?.error && !data.firmwareOutdated && (
          <MessageBar intent="error">
            <MessageBarBody>{data.error}</MessageBarBody>
          </MessageBar>
        )}

        {busy && progress && (
          <div className={s.confirmBox}>
            <div className={s.panelHeader}>
              <Body1Strong>
                {progress.phase === "writingSave"
                  ? t("operator.progress.writingSave")
                  : progress.phase === "readingSave"
                    ? t("operator.progress.readingSave")
                    : t("operator.progress.readingRom")}
              </Body1Strong>
              <Button
                appearance="secondary"
                size="small"
                icon={<DismissRegular />}
                onClick={() => void operatorCancel()}
              >
                {t("common.cancel")}
              </Button>
            </div>
            <ProgressBar
              value={progress.total > 0 ? Math.min(1, progress.done / progress.total) : undefined}
            />
            <Caption1 className={s.muted}>
              {formatBytes(progress.done)} / {formatBytes(progress.total)}
            </Caption1>
          </div>
        )}
      </section>

      <div className={s.gridTwo}>
        {/* Cartucho: Core, Backup e Restauração de Save */}
        <section className={s.panel}>
          <div className={s.panelHeader}>
            <Subtitle2>{t("operator.sections.cartridge")}</Subtitle2>
            {cart?.headerValid && (
              <div className={s.badgeRow}>
                {cart.counterfeit && (
                  <Badge appearance="tint" color="danger">
                    {t("operator.cart.counterfeit")}
                  </Badge>
                )}
                {cart.flashcart && (
                  <Badge appearance="tint" color="warning">
                    {t("operator.cart.flashcart")}
                  </Badge>
                )}
                {cart.hasRtc && <Badge appearance="tint">RTC</Badge>}
                {cart.hasRumble && <Badge appearance="tint">{t("operator.cart.rumble")}</Badge>}
                {cart.hasSensor && <Badge appearance="tint">{t("operator.cart.sensor")}</Badge>}
                {cart.isPocketCamera && <Badge appearance="tint">Pocket Camera</Badge>}
              </div>
            )}
          </div>

          {!cart?.headerValid ? (
            <Body1 className={s.muted}>{t("operator.cart.insertHint")}</Body1>
          ) : (
            <>
              {coreOptions.length > 0 ? (
                <SelectBlock
                  label={t("operator.cart.coreLabel")}
                  description={t("operator.cart.coreDesc")}
                  value={effectiveCore}
                  options={coreOptions}
                  onChange={setSelectedCore}
                />
              ) : (
                <MessageBar intent="warning">
                  <MessageBarBody>{t("operator.cart.noCoreInstalled")}</MessageBarBody>
                </MessageBar>
              )}

              <Checkbox
                checked={importToLibrary}
                onChange={(_, d) => setImportToLibrary(Boolean(d.checked))}
                label={t("operator.backup.importToLibrary")}
              />

              <div className={s.buttonRow}>
                <Button
                  appearance="secondary"
                  icon={<ArrowDownloadRegular />}
                  disabled={busy}
                  onClick={() =>
                    backupMut.mutate({ includeRom: true, includeSave: cart.saveSize > 0 })
                  }
                >
                  {t("operator.backup.romAndSaveBtn")}
                </Button>
                {cart.saveSize > 0 && (
                  <Button
                    appearance="secondary"
                    icon={<ArrowDownloadRegular />}
                    disabled={busy}
                    onClick={() => backupMut.mutate({ includeRom: false, includeSave: true })}
                  >
                    {t("operator.backup.saveOnlyBtn")}
                  </Button>
                )}
                {cart.writable && (
                  <Button
                    appearance="secondary"
                    icon={<ArrowUploadRegular />}
                    disabled={busy}
                    onClick={() => void chooseRestoreFile()}
                  >
                    {t("operator.restore.pickFileBtn")}
                  </Button>
                )}
              </div>

              {!cart.writable && cart.saveSize > 0 && (
                <Caption1 className={s.muted}>{t("operator.cart.writeBlocked")}</Caption1>
              )}

              {pendingRestorePath && (
                <div className={s.confirmBox}>
                  <MessageBar intent="warning" icon={<WarningRegular />}>
                    <MessageBarBody>
                      {t("operator.restore.confirmBody", { file: pendingRestorePath })}
                    </MessageBarBody>
                  </MessageBar>
                  <div className={s.buttonRow}>
                    <Button
                      appearance="primary"
                      icon={<ArrowUploadRegular />}
                      disabled={busy}
                      onClick={() => restoreMut.mutate(pendingRestorePath)}
                    >
                      {t("operator.restore.confirmYes")}
                    </Button>
                    <Button
                      appearance="secondary"
                      disabled={busy}
                      onClick={() => setPendingRestorePath(null)}
                    >
                      {t("common.cancel")}
                    </Button>
                  </div>
                </div>
              )}
            </>
          )}
        </section>

        {/* Relógio do cartucho (RTC) e LED */}
        <section className={s.panel}>
          <div className={s.panelHeader}>
            <Subtitle2>{t("operator.sections.rtcAndLed")}</Subtitle2>
          </div>

          <div className={s.buttonRow}>
            <Button
              appearance="secondary"
              icon={<ClockRegular />}
              disabled={!data?.connected || !data.capabilities.rtcRead || busy || rtcReadMut.isPending}
              onClick={() => rtcReadMut.mutate()}
            >
              {t("operator.rtc.readBtn")}
            </Button>
            {rtcReadMut.data?.supported && rtcReadMut.data.canSyncSystemTime && (
              <Button
                appearance="secondary"
                disabled={busy || rtcSyncMut.isPending}
                onClick={() => setConfirmRtcSync(true)}
              >
                {t("operator.rtc.syncBtn")}
              </Button>
            )}
          </div>

          {rtcReadMut.data && (
            <Caption1 className={s.muted}>
              {rtcReadMut.data.supported
                ? t("operator.rtc.value", { summary: rtcReadMut.data.summary })
                : t("operator.rtc.unsupported")}
            </Caption1>
          )}

          {confirmRtcSync && (
            <div className={s.confirmBox}>
              <Body1>{t("operator.rtc.confirmSync")}</Body1>
              <div className={s.buttonRow}>
                <Button
                  appearance="primary"
                  disabled={rtcSyncMut.isPending}
                  onClick={() => rtcSyncMut.mutate()}
                >
                  {t("operator.rtc.confirmYes")}
                </Button>
                <Button appearance="secondary" onClick={() => setConfirmRtcSync(false)}>
                  {t("common.cancel")}
                </Button>
              </div>
            </div>
          )}

          <Body1Strong>{t("operator.led.title")}</Body1Strong>
          <div className={s.buttonRow}>
            {(
              [
                ["release", "operator.led.release"],
                ["reading", "operator.led.blue"],
                ["playing", "operator.led.green"],
                ["writing", "operator.led.amber"],
                ["off", "operator.led.off"],
              ] as const
            ).map(([preset, key]) => (
              <Button
                key={preset}
                appearance="secondary"
                icon={<LightbulbRegular />}
                disabled={!data?.connected || !data.capabilities.led || busy || ledMut.isPending}
                onClick={() => ledMut.mutate(preset)}
              >
                {t(key)}
              </Button>
            ))}
          </div>
        </section>
      </div>

      {/* Cópias locais de recuperação e dumps */}
      <section className={s.panel}>
        <div className={s.panelHeader}>
          <Subtitle2>{t("operator.sections.backups")}</Subtitle2>
          <Caption1 className={s.muted}>{t("operator.backups.subtitle")}</Caption1>
        </div>

        {(backups.data ?? []).length === 0 ? (
          <Caption1 className={s.muted}>{t("operator.backups.empty")}</Caption1>
        ) : (
          <div className={s.backupList}>
            {(backups.data ?? []).slice(0, 12).map((b) => (
              <div key={b.path} className={s.backupRow}>
                <div>
                  <Body1Strong>{b.fileName}</Body1Strong>{" "}
                  <Badge appearance="outline">{b.kind}</Badge>
                  <div>
                    <Caption1 className={s.muted}>{formatBytes(b.sizeBytes)}</Caption1>
                  </div>
                </div>
                {cart?.writable && (b.fileName.endsWith(".sav") || b.fileName.endsWith(".srm")) && (
                  <Button
                    appearance="secondary"
                    size="small"
                    icon={<ArrowUploadRegular />}
                    disabled={busy}
                    onClick={() => setPendingRestorePath(b.path)}
                  >
                    {t("operator.restore.restoreThis")}
                  </Button>
                )}
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
