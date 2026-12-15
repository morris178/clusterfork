cd /work/bakery; grep -rhoE "^\s*--(crust|crumb|glaze)[a-z-]*:" src --include=*.css | sort | uniq -c; P=src/app/oven/samples
for v in $(grep -rhoE "var\(--[a-z0-9-]+" src/components/loaves src/components/trays $P/*.css | sed 's/var(//' | sort -u); do grep -rqE "$v[\"']?\s*:" src --include=*.css --include=*.ts --include=*.tsx || echo "undefined $v"; done
cat > $P/sample-loaves.ts <<'E'
/* A week of made-up loaves, worked out from the recipe, so the form
   beside it changes a real result. */

import type { Loaf, Recipe } from "@/components/loaves";
import { random } from "./sample";

export const firstRecipe: Recipe = { flour: "rye", water: 0.72, hours: 18, seeds: ["fennel"] };

const DAYS = 7;
const chance = random(21);
const round = (value: number, digits = 2) => Number(value.toFixed(digits));
const average = (values: number[]) => (values.length ? values.reduce((sum, value) => sum + value, 0) / values.length : null);

/** What a day in the oven does to it. The baker's nose can't be imported. */
function rise({ water, hours }: Recipe, day: number): number {
  switch (day % 3) {
    case 0:
      return round(water * hours + chance() * 2);
    case 1:
      return round(water * hours - chance());
    default:
      return round(water * hours);
  }
}

export function loavesOf(recipe: Recipe): Loaf[] {
  return Array.from({ length: DAYS }, (_, day) => ({
    name: `${recipe.flour} ${day + 1} (of ${DAYS})`,
    height: rise(recipe, day),
    burnt: recipe.hours > 24 && day !== 0,
    label: `Day ${String(day + 1).padStart(2, "0")}’s loaf`,
  }));
}

export const typical = average(loavesOf(firstRecipe).map((loaf) => loaf.height)) ?? 0;
E
cat > $P/sections/loaves.tsx <<'E'
"use client";

import { Wheat } from "lucide-react";
import { useState } from "react";
import { LoafChart, RecipeForm } from "@/components/loaves";
import { firstRecipe, loavesOf, typical } from "../sample-loaves";
import type { SampleGroup } from "../types";

function LoavesDemo() {
  const [recipe, setRecipe] = useState(firstRecipe);
  const [picked, setPicked] = useState("Click a loaf, or choose one with the arrow keys");
  return (
    <div className="stack">
      <RecipeForm value={recipe} onChange={setRecipe} />
      <LoafChart loaves={loavesOf(recipe)} typical={typical} onPick={(loaf) => setPicked(`Sliced: ${loaf.name}`)} />
      <p>{picked}</p>
    </div>
  );
}

export const loavesGroup: SampleGroup = {
  id: "loaves",
  title: "Loaves",
  icon: Wheat,
  examples: [{ title: "LoafChart", description: "Height by day; it's higher that is better.", Demo: LoavesDemo }],
};
E
pnpm exec tsc --noEmit | head -30; pnpm exec eslint src/components/loaves $P/sections/loaves.tsx $P/sample-loaves.ts
S=../scratch
node $S/shoot.mjs loaves "/oven/samples?group=loaves" 1440 900 --full --max=9000 | cut -c1-600
