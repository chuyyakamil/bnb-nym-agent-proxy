// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import {Test} from "forge-std/Test.sol";
import {AgentSpendVault} from "../src/AgentSpendVault.sol";
import {ReentrantAgent} from "./Helpers.sol";

/// Drives the vault as owner and as a hostile re-entrant agent. The model below is kept
/// from balance changes only; it never reads the vault's own accounting.
contract Handler is Test {
    AgentSpendVault public immutable vault;
    address public immutable owner;
    ReentrantAgent public immutable agent;
    address payable[] public recipients;

    mapping(address => bool) public allowed;
    uint256 public perTx;
    uint256 public daily;
    bool public paused;

    uint256 public day;
    uint256 public paidThisDay;
    uint256 public totalPaid;
    uint256 public totalWithdrawn;
    uint256 public totalDeposited;

    uint256 public overDaily;
    uint256 public overPerTx;
    uint256 public toForbidden;
    uint256 public whilePaused;
    uint256 public withdrawFailures;
    uint256 public wrongRejections;
    uint256 public emptyPays;

    constructor(AgentSpendVault vault_, address owner_, ReentrantAgent agent_, uint256 perTx_, uint256 daily_) {
        vault = vault_;
        owner = owner_;
        agent = agent_;
        perTx = perTx_;
        daily = daily_;
        totalDeposited = address(vault_).balance;
        recipients.push(payable(address(agent_)));
        recipients.push(payable(owner_));
        for (uint256 i = 1; i < 4; i++) {
            recipients.push(payable(address(uint160(0xBEEF00 + i))));
        }
    }

    /// Two in every n + 2 seeds give an address that is never allowed.
    function _pick(uint256 seed) internal view returns (address payable) {
        uint256 n = recipients.length;
        if (seed % (n + 2) < n) return recipients[seed % (n + 2)];
        return payable(address(uint160(uint256(keccak256(abi.encode(seed))))));
    }

    function pay(uint256 who, uint256 nested, uint256 amount, uint256 ref) external {
        address payable to = _pick(who);
        agent.setNestedTo(_pick(nested));
        // Few enough references that many calls repeat one. Zero is included.
        bytes32 memo = bytes32(ref % 24);
        amount = bound(amount, 0, 4 ether);
        uint256 today = block.timestamp / 1 days;
        if (today != day) {
            day = today;
            paidThisDay = 0;
        }
        uint256 beforeVault = address(vault).balance;
        uint256[] memory beforeBal = new uint256[](recipients.length);
        for (uint256 i; i < recipients.length; i++) {
            beforeBal[i] = recipients[i].balance;
        }
        bool shouldPay = memo != 0 && agent.timesPaid(memo) == 0 && !paused && amount != 0 && allowed[to]
            && amount <= perTx && paidThisDay + amount <= daily && amount <= beforeVault;

        try agent.attack(to, amount, memo) {
            uint256 moved = beforeVault - address(vault).balance;
            paidThisDay += moved;
            totalPaid += moved;
            if (moved == 0) emptyPays++;
            if (paidThisDay > daily) overDaily++;
            if (paused) whilePaused++;

            uint256 toAllowed;
            for (uint256 i; i < recipients.length; i++) {
                uint256 gain = recipients[i].balance - beforeBal[i];
                if (allowed[recipients[i]]) toAllowed += gain;
                // A plain address is paid at most once per attack. The agent can be paid many times.
                if (i != 0 && gain > perTx) overPerTx++;
            }
            if (agent.largest() > perTx) overPerTx++;
            // Also counts money sent to an address outside the list.
            if (toAllowed != moved) toForbidden++;
        } catch {
            if (shouldPay) wrongRejections++;
        }
    }

    /// Whatever state the run ended in, the owner can get payments and withdrawals going again.
    function proveLive() external {
        address payable to = recipients[2];
        vm.warp(block.timestamp + 1 days);
        vm.deal(address(vault), 3 ether);
        vm.startPrank(owner);
        vault.pause(false);
        vault.setLimits(1 ether, 1 ether);
        vault.setRecipient(to, true);
        vm.stopPrank();
        uint256 beforeBal = to.balance;
        agent.attack(to, 1 ether, "live");
        assertEq(to.balance - beforeBal, 1 ether, "pay moved nothing");

        beforeBal = address(0xCAFE00).balance;
        vm.prank(owner);
        vault.withdraw(payable(address(0xCAFE00)), 2 ether);
        assertEq(address(0xCAFE00).balance - beforeBal, 2 ether, "withdraw moved nothing");
        assertEq(address(vault).balance, 0);
    }

    function setRecipient(uint256 who, bool ok) external {
        address to = recipients[who % recipients.length];
        vm.prank(owner);
        vault.setRecipient(to, ok);
        allowed[to] = ok;
    }

    function setLimits(uint256 perTx_, uint256 daily_) external {
        perTx = bound(perTx_, 0, 3 ether);
        daily = bound(daily_, 0, 8 ether);
        vm.prank(owner);
        vault.setLimits(perTx, daily);
    }

    function pause(uint256 seed) external {
        paused = seed % 4 == 0;
        vm.prank(owner);
        vault.pause(paused);
    }

    function rotateAgent(bool revoke) external {
        vm.startPrank(owner);
        if (revoke) vault.setAgent(address(0));
        vault.setAgent(address(agent));
        vm.stopPrank();
    }

    function withdraw(uint256 amount) external {
        amount = bound(amount, 0, address(vault).balance / 10);
        vm.prank(owner);
        try vault.withdraw(payable(address(0xCAFE00)), amount) {
            totalWithdrawn += amount;
        } catch {
            withdrawFailures++;
        }
    }

    function deposit(uint256 amount) external {
        amount = bound(amount, 0, 5 ether);
        vm.deal(address(this), amount);
        (bool ok,) = address(vault).call{value: amount}("");
        require(ok);
        totalDeposited += amount;
    }

    function warp(uint256 secs) external {
        vm.warp(block.timestamp + bound(secs, 1, 12 hours));
    }
}

contract AgentSpendVaultInvariantTest is Test {
    AgentSpendVault vault;
    Handler handler;

    function setUp() public {
        vm.warp(1767225600);
        address owner = makeAddr("owner");
        ReentrantAgent agent = new ReentrantAgent();
        vault = new AgentSpendVault(owner, address(agent), 1 ether, 5 ether);
        agent.setVault(vault);
        vm.deal(address(vault), 1000 ether);
        handler = new Handler(vault, owner, agent, 1 ether, 5 ether);
        // Start with two allowed recipients so runs do not waste most calls on rejected payments.
        handler.setRecipient(0, true);
        handler.setRecipient(2, true);
        targetContract(address(handler));
        bytes4[] memory skip = new bytes4[](1);
        skip[0] = Handler.proveLive.selector;
        excludeSelector(FuzzSelector({addr: address(handler), selectors: skip}));
    }

    function invariant_agentStaysWithinDailyLimit() public view {
        assertEq(handler.overDaily(), 0);
    }

    function invariant_agentStaysWithinPerTxLimit() public view {
        assertEq(handler.overPerTx(), 0);
    }

    function invariant_onlyAllowedRecipientsArePaid() public view {
        assertEq(handler.toForbidden(), 0);
    }

    function invariant_pauseStopsPaymentsNotWithdrawals() public view {
        assertEq(handler.whilePaused(), 0);
        assertEq(handler.withdrawFailures(), 0);
    }

    function invariant_noMemoIsPaidTwice() public view {
        assertEq(handler.agent().duplicates(), 0);
    }

    function invariant_validPaymentsSucceed() public view {
        assertEq(handler.wrongRejections(), 0);
        assertEq(handler.emptyPays(), 0);
    }

    function invariant_balanceIsConserved() public view {
        assertEq(address(vault).balance, handler.totalDeposited() - handler.totalWithdrawn() - handler.totalPaid());
    }

    function afterInvariant() public {
        handler.proveLive();
    }
}
