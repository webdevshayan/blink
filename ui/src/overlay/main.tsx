import { createRoot } from "react-dom/client";
import OverlayRoot from "./OverlayRoot";
import "./overlay.css";

createRoot(document.getElementById("root")!).render(<OverlayRoot />);
