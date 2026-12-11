import { Injectable } from "@angular/core";
import type { Order } from "./order";
import * as util from "./util";
const fs = require("fs");
export * from "./more";

/** Adds two numbers. */
export function add(a: number, b: number): number {
  return a + b;
}

// Orders are cached for a minute.
@Injectable()
export class OrderService<T extends Order> extends BaseService<T> implements IPriced, Disposable {
  @Input() label: string = "orders";
  private static readonly TTL = 60;

  constructor(private readonly repo: Repo) {
    super();
  }

  /** Cancels an order. */
  @Post("orders/:id/cancel")
  async cancel(id: number): Promise<void> {
    await this.repo.cancel(id);
  }

  get size(): number {
    return 0;
  }

  handler = (event: Event) => {
    console.log(event);
  };
}

export interface IPriced extends Base {
  price(): number;
  label: string;
}

export type OrderId = string | number;

export enum State {
  Pending,
  Paid = 2,
}

export const handler = async (req: Request) => {
  return add(1, 2);
};

export const config = { retries: 3, run: () => 1 };
export const limit = 5;

export default class {
  run() {}
}

declare module "legacy" {
  export function old(): void;
}

namespace Tools {
  export class Hammer {}
}
