"""Orders microservice for manually testing the proxy."""

from fastapi import FastAPI, HTTPException

app = FastAPI(
    title="Proxyma test orders API",
    docs_url=None,
    redoc_url=None,
    openapi_url=None,
)

ORDERS: dict[int, dict[str, object]] = {
    1: {"id": 1, "item": "keyboard", "quantity": 2},
    2: {"id": 2, "item": "mouse", "quantity": 1},
}


@app.get("/health")
async def health() -> dict[str, str]:
    return {"service": "orders", "status": "ok"}


@app.get("/orders/{order_id}")
async def get_order(order_id: int) -> dict[str, object]:
    order = ORDERS.get(order_id)
    if order is None:
        raise HTTPException(status_code=404, detail="order not found")
    return order
