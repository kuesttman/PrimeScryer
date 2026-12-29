export type FileTagAssignment = {
  origin: "MANUAL" | "RULE" | "COMPUTED";
  definition: {
    id: string;
    code: string;
    name: string | null;
    color: string;
    symbol: string;
    readOnly: boolean;
  };
};
