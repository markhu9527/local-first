import type { TFunction } from "i18next";
import { zhCN } from "./locales/zh-CN";

type ErrorCode = keyof typeof zhCN.errors;
export type UiError = { code: ErrorCode; fileName?: string; failures?: number };

function isErrorCode(value: unknown): value is ErrorCode {
  return typeof value === "string" && Object.hasOwn(zhCN.errors, value);
}

// 保留错误码和插值参数，显示中的错误也能随语言切换。
export function uiError(cause: unknown): UiError {
  if (!cause || typeof cause !== "object" || !("code" in cause) || !isErrorCode(cause.code)) {
    return { code: "unknown" };
  }
  if (cause.code === "fileNameTooLong" || cause.code === "fileUnreadable") {
    if (!("fileName" in cause) || typeof cause.fileName !== "string") return { code: "unknown" };
    return { code: cause.code, fileName: cause.fileName };
  }
  return { code: cause.code };
}

export function errorMessage(t: TFunction, error: UiError) {
  const message = t(`errors.${error.code}`, { fileName: error.fileName ?? "" });
  return error.failures && error.failures > 1
    ? t("failures", { message, count: error.failures })
    : message;
}
