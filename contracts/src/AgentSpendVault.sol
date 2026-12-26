// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

/// @title AgentSpendVault
/// @notice Holds native BNB for an AI agent and caps what the agent key can move.
/// All transfers are public. The vault gives no onchain privacy.
contract AgentSpendVault {
    error NotOwner();
    error NotAgent();
    error InvalidAddress();
    error AgentIsOwner();
    error IsPaused();
    error ZeroAmount();
    error InvalidMemo();
    error MemoUsed(bytes32 memo);
    error RecipientNotAllowed(address to);
    error PerTxLimitExceeded(uint256 amount, uint256 limit);
    error DailyLimitExceeded(uint256 amount, uint256 remaining);
    error InsufficientBalance(uint256 amount, uint256 balance);
    error TransferFailed();

    event Paid(address indexed to, uint256 amount, bytes32 indexed memo);
    event RecipientSet(address indexed recipient, bool allowed);
    event LimitsSet(uint256 perTxLimit, uint256 dailyLimit);
    event AgentSet(address indexed agent);
    event PausedSet(bool paused);
    event Withdrawn(address indexed to, uint256 amount);

    address public immutable owner;
    address public agent;
    bool public paused;
    uint256 public perTxLimit;
    uint256 public dailyLimit;

    /// @dev Days since the Unix epoch, UTC. `_spent` only counts when `_day` is today.
    uint256 private _day;
    uint256 private _spent;
    mapping(address => bool) private _allowed;
    mapping(bytes32 => bool) private _memoUsed;

    modifier onlyOwner() {
        if (msg.sender != owner) revert NotOwner();
        _;
    }

    constructor(address owner_, address agent_, uint256 perTxLimit_, uint256 dailyLimit_) {
        if (owner_ == address(0) || agent_ == address(0)) revert InvalidAddress();
        if (owner_ == agent_) revert AgentIsOwner();
        owner = owner_;
        agent = agent_;
        perTxLimit = perTxLimit_;
        dailyLimit = dailyLimit_;
        emit AgentSet(agent_);
        emit LimitsSet(perTxLimit_, dailyLimit_);
    }

    receive() external payable {}

    /// @notice Pay an allowed recipient within both limits.
    /// @param memo Unique payment reference. Each one can be paid once, ever.
    function pay(address payable to, uint256 amount, bytes32 memo) external {
        if (msg.sender != agent) revert NotAgent();
        if (paused) revert IsPaused();
        if (memo == bytes32(0)) revert InvalidMemo();
        if (_memoUsed[memo]) revert MemoUsed(memo);
        if (amount == 0) revert ZeroAmount();
        if (!_allowed[to]) revert RecipientNotAllowed(to);
        if (amount > perTxLimit) revert PerTxLimitExceeded(amount, perTxLimit);
        uint256 remaining = remainingToday();
        if (amount > remaining) revert DailyLimitExceeded(amount, remaining);

        // Recorded before the call: the recipient may itself be the agent and re-enter.
        _memoUsed[memo] = true;
        uint256 today = block.timestamp / 1 days;
        if (_day != today) {
            _day = today;
            _spent = amount;
        } else {
            _spent += amount;
        }
        emit Paid(to, amount, memo);
        _send(to, amount);
    }

    function setRecipient(address recipient, bool allowed) external onlyOwner {
        if (recipient == address(0) || recipient == address(this)) revert InvalidAddress();
        _allowed[recipient] = allowed;
        emit RecipientSet(recipient, allowed);
    }

    /// @notice Takes effect at once. What was already spent today still counts.
    function setLimits(uint256 perTxLimit_, uint256 dailyLimit_) external onlyOwner {
        perTxLimit = perTxLimit_;
        dailyLimit = dailyLimit_;
        emit LimitsSet(perTxLimit_, dailyLimit_);
    }

    /// @notice Replace the agent key. The zero address revokes it. Today's spend carries over.
    function setAgent(address agent_) external onlyOwner {
        if (agent_ == owner) revert AgentIsOwner();
        if (agent_ == address(this)) revert InvalidAddress();
        agent = agent_;
        emit AgentSet(agent_);
    }

    /// @notice Blocks `pay` only. Owner functions and deposits keep working.
    function pause(bool paused_) external onlyOwner {
        paused = paused_;
        emit PausedSet(paused_);
    }

    /// @notice Not subject to pause, limits or the allowlist.
    function withdraw(address payable to, uint256 amount) external onlyOwner {
        if (to == address(0) || to == address(this)) revert InvalidAddress();
        emit Withdrawn(to, amount);
        _send(to, amount);
    }

    /// @notice Unused part of today's limit. Ignores pause and the vault balance.
    function remainingToday() public view returns (uint256) {
        uint256 spent = _day == block.timestamp / 1 days ? _spent : 0;
        return spent < dailyLimit ? dailyLimit - spent : 0;
    }

    function isRecipient(address recipient) external view returns (bool) {
        return _allowed[recipient];
    }

    function isMemoUsed(bytes32 memo) external view returns (bool) {
        return _memoUsed[memo];
    }

    function _send(address payable to, uint256 amount) private {
        if (amount > address(this).balance) revert InsufficientBalance(amount, address(this).balance);
        (bool ok,) = to.call{value: amount}("");
        if (!ok) revert TransferFailed();
    }
}
