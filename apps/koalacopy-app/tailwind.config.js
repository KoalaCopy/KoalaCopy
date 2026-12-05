/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{js,ts,jsx,tsx}"],
  theme: {
    extend: {
      colors: {
        canvas: { DEFAULT: "#17181c", deep: "#202126" },
        surface: "#202126",
        accent: "var(--accent)",
      },
    },
  },
  plugins: [],
};
