/** 将 9 位识别码格式化为 3-3-3 分组展示；非数字字符一律剔除。 */
export const formatId = (id: string): string =>
  id.replace(/\D/g, "").slice(0, 9).replace(/(\d{3})(?=\d)/g, "$1 ");
