const path = require("path");
import { a } from "./a.js";

/**
 * Joins things.
 * @param {string} x
 */
function join(x) {
  return path.join(x);
}

class Greeter extends Base {
  static count = 0;
  #secret = 1;

  constructor(name) {
    super();
    this.name = name;
  }

  hello() {
    return "hi " + this.name;
  }
}

export const run = () => 1;
module.exports = { join, Greeter };
