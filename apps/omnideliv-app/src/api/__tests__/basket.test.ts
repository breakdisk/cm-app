import { ApiError, apiFetch } from "../client";
import { addToOpenBasket, type BasketView } from "../basket";

jest.mock("../client", () => {
  const actual = jest.requireActual("../client");
  return { ApiError: actual.ApiError, apiFetch: jest.fn() };
});

const fetchMock = apiFetch as jest.Mock;
const basket = (id: string): BasketView => ({
  id, status: "draft", goods_total_cents: 0, lines_awaiting_review: 0,
});

beforeEach(() => fetchMock.mockReset());

describe("addToOpenBasket", () => {
  it("opens a basket on the first add", async () => {
    fetchMock.mockResolvedValueOnce(basket("b1")).mockResolvedValueOnce(basket("b1"));
    const r = await addToOpenBasket(null, "v", "i");
    expect(r.id).toBe("b1");
    expect(fetchMock.mock.calls[0][0]).toBe("/v1/omnideliv/baskets");
    expect(fetchMock.mock.calls[1][0]).toBe("/v1/omnideliv/baskets/b1/lines");
  });

  it("starts a fresh basket when the held one was already ordered", async () => {
    fetchMock
      .mockRejectedValueOnce(new ApiError(409, "this basket has already been ordered"))
      .mockResolvedValueOnce(basket("b2"))
      .mockResolvedValueOnce(basket("b2"));
    const r = await addToOpenBasket(basket("b1"), "v", "i");
    expect(r.id).toBe("b2");
    expect(fetchMock.mock.calls[2][0]).toBe("/v1/omnideliv/baskets/b2/lines");
  });

  it("does not loop: a 409 on a brand-new basket surfaces", async () => {
    fetchMock
      .mockResolvedValueOnce(basket("b1"))
      .mockRejectedValueOnce(new ApiError(409, "closed"));
    await expect(addToOpenBasket(null, "v", "i")).rejects.toThrow("closed");
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("leaves other errors alone", async () => {
    fetchMock.mockRejectedValueOnce(new ApiError(400, "Size needs at least 1 selection"));
    await expect(addToOpenBasket(basket("b1"), "v", "i")).rejects.toThrow("Size needs");
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});
