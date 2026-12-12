import {
  Badge,
  Body1Strong,
  Button,
  Caption1,
  ProgressBar,
  makeStyles,
  tokens,
} from "@fluentui/react-components";
import {
  DeveloperBoardRegular,
  OpenRegular,
  PlayRegular,
} from "@fluentui/react-icons";
import { useMutation, useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router-dom";
import {
  onOperatorProgress,
  operatorPlayCartridge,
  operatorStatus,
  type OperatorProgressDto,
} from "../lib/tauri";
import { errorToast } from "../lib/toast";
import { OPERATOR_CARTRIDGE_ROM_ID } from "../screens/play/useLaunchInfo";
import { useToastStore } from "../stores/useToastStore";

const useStyles = makeStyles({
  card: {
    display: "flex",
    flexDirection: "column",
    gap: tokens.spacingVerticalM,
    padding: `${tokens.spacingVerticalL} ${tokens.spacingHorizontalXL}`,
    marginTop: tokens.spacingVerticalM,
    borderRadius: tokens.borderRadiusLarge,
    backgroundColor: "var(--reemuSurface1)",
    backgroundImage:
      "linear-gradient(135deg, color-mix(in srgb, var(--reemuSurface1), var(--reemuBrandAccent) 18%) 0%, var(--reemuSurface1) 60%)",
    boxShadow: "inset 0 0 0 1px var(--reemuCardStroke)",
    ["--colorNeutralBackground2" as string]: "var(--reemuSurface2)",
    ["--colorNeutralBackground3" as string]: "var(--reemuSurface3)",
  },
  row: {
    display: "flex",
    alignItems: "center",
    justifyContent: "space-between",
    gap: tokens.spacingHorizontalL,
    flexWrap: "wrap",
  },
  identity: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalM,
    minWidth: 0,
  },
  iconBox: {
    width: "44px",
    height: "44px",
    borderRadius: tokens.borderRadiusCircular,
    backgroundColor: "var(--reemuSurface2)",
    color: "var(--reemuBrandAccent)",
    boxShadow: "0 0 0 1px var(--reemuBrandAccent)",
    display: "flex",
    alignItems: "center",
    justifyContent: "center",
    fontSize: "22px",
    flexShrink: 0,
  },
  meta: {
    display: "flex",
    flexDirection: "column",
    gap: "2px",
    minWidth: 0,
  },
  titleLine: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalS,
    flexWrap: "wrap",
  },
  muted: {
    color: tokens.colorNeutralForeground3,
  },
  actions: {
    display: "flex",
    alignItems: "center",
    gap: tokens.spacingHorizontalS,
    flexWrap: "wrap",
  },
});

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(bytes % (1024 * 1024) === 0 ? 0 : 1)} MiB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KiB`;
  return `${bytes} B`;
}

/**
 * Cartão dinâmico exibido na tela Início somente quando um Epilogue GB Operator
 * ou SN Operator está conectado via USB.
 */
export function HomeOperatorCard() {
  const { t } = useTranslation();
  const s = useStyles();
  const navigate = useNavigate();
  const push = useToastStore((st) => st.push);
  const [progress, setProgress] = useState<OperatorProgressDto | null>(null);

  const status = useQuery({
    queryKey: ["operator-status"],
    queryFn: operatorStatus,
    refetchInterval: (q) => (q.state.status === "error" ? false : 5_000),
    retry: false,
  });

  useEffect(() => {
    return onOperatorProgress((p) => setProgress(p));
  }, []);

  const playMut = useMutation({
    mutationFn: () => operatorPlayCartridge(null),
    onSuccess: (res) => {
      setProgress(null);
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

  const data = status.data;
  if (!data || !data.connected) return null;

  const cart = data.cartridge;
  const canPlay =
    Boolean(cart?.headerValid && cart.romSize > 0 && cart.recommendedCoreId) &&
    !data.firmwareOutdated;

  return (
    <section className={s.card} aria-label={t("operator.home.ariaLabel")}>
      <div className={s.row}>
        <div className={s.identity}>
          <div className={s.iconBox} aria-hidden>
            <DeveloperBoardRegular />
          </div>
          <div className={s.meta}>
            <div className={s.titleLine}>
              <Body1Strong>
                {cart?.headerValid ? cart.title : (data.deviceName ?? t("operator.title"))}
              </Body1Strong>
              <Badge appearance="tint" color={data.firmwareOutdated ? "warning" : "brand"}>
                {data.deviceName ?? t("operator.title")}
              </Badge>
              {cart?.headerValid && cart.systemId && (
                <Badge appearance="outline">{cart.systemId.toUpperCase()}</Badge>
              )}
            </div>
            <Caption1 className={s.muted}>
              {data.firmwareOutdated
                ? t("operator.home.firmwareOutdated")
                : cart?.headerValid
                  ? t("operator.home.cartSummary", {
                      rom: formatBytes(cart.romSize),
                      save:
                        cart.saveSize > 0
                          ? formatBytes(cart.saveSize)
                          : t("operator.cart.noSave"),
                    })
                  : t("operator.home.emptySlot")}
            </Caption1>
          </div>
        </div>

        <div className={s.actions}>
          {canPlay && (
            <Button
              appearance="primary"
              icon={<PlayRegular />}
              disabled={playMut.isPending || data.busy}
              onClick={() => playMut.mutate()}
            >
              {playMut.isPending ? t("operator.actions.loading") : t("operator.actions.play")}
            </Button>
          )}
          <Button
            appearance="secondary"
            icon={<OpenRegular />}
            onClick={() => navigate("/operator")}
          >
            {t("operator.home.openHub")}
          </Button>
        </div>
      </div>

      {playMut.isPending && progress && (
        <ProgressBar
          value={progress.total > 0 ? Math.min(1, progress.done / progress.total) : undefined}
        />
      )}
    </section>
  );
}
