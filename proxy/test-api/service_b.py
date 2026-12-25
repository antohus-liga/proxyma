"""Users microservice for manually testing the proxy."""

from fastapi import FastAPI, HTTPException

app = FastAPI(
    title="Proxyma test users API",
    docs_url=None,
    redoc_url=None,
    openapi_url=None,
)

USERS: dict[int, dict[str, object]] = {
    1: {"id": 1, "name": "Ada Lovelace", "role": "admin"},
    2: {"id": 2, "name": "Linus Torvalds", "role": "member"},
}


@app.get("/health")
async def health() -> dict[str, str]:
    return {"service": "users", "status": "ok"}


@app.get("/users/{user_id}")
async def get_user(user_id: int) -> dict[str, object]:
    user = USERS.get(user_id)
    if user is None:
        raise HTTPException(status_code=404, detail="user not found")
    return user
